use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use futures_util::StreamExt;

use crate::auth::extractor::authenticate_dav;
use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::webdav::storage;

/// `GET/PUT/... /remote.php/dav/files/{username}`
pub async fn files_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    dispatch(req, payload, pool, config, username.into_inner(), String::new()).await
}

/// `/remote.php/dav/files/{username}/{path:.*}`
pub async fn files_path(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, rel) = path.into_inner();
    dispatch(req, payload, pool, config, username, rel).await
}

/// `/remote.php/dav/uploads/{username}` (staging root)
pub async fn uploads_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    dispatch(
        req,
        payload,
        pool,
        config,
        username.into_inner(),
        "uploads".to_string(),
    )
    .await
}

/// `/remote.php/dav/uploads/{username}/{upload_id}` (staging dir itself)
pub async fn uploads_id(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, upload_id) = path.into_inner();
    dispatch(
        req,
        payload,
        pool,
        config,
        username,
        format!("uploads/{upload_id}/"),
    )
    .await
}

/// `/remote.php/dav/uploads/{username}/{upload_id}/{path:.*}`
pub async fn uploads_path(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String, String)>,
) -> HttpResponse {
    let (username, upload_id, rest) = path.into_inner();
    let rel = format!("uploads/{upload_id}/{}", rest.trim_matches('/'));
    dispatch(req, payload, pool, config, username, rel).await
}

/// Shared entry point: authenticate, authorize path ownership, and route
/// by HTTP method. `rel_path` is relative to the user's
/// `<data_dir>/users/<user>/` directory (empty for the files root,
/// `uploads/...` for chunked upload staging).
pub async fn dispatch(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: String,
    rel_path_raw: String,
) -> HttpResponse {
    let result = run(req, payload, pool.get_ref(), &config, &username, &rel_path_raw).await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

async fn run(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    username: &str,
    rel_path_raw: &str,
) -> Result<HttpResponse, AppError> {
    let headers = req.headers().clone();
    let user = authenticate_dav(&headers, pool, config).await?;
    if user.username != username {
        return Err(AppError::Forbidden(format!(
            "path belongs to '{}' but authenticated as '{}'",
            username, user.username
        )));
    }

    let rel = storage::percent_decode(rel_path_raw)
        .trim_matches('/')
        .to_string();
    let root = storage::user_root(config, username);
    if !root.exists() {
        std::fs::create_dir_all(&root)?;
    }
    let abs = storage::resolve_within_root(config, username, &rel)?;

    let method = req.method().as_str();
    match method {
        "PROPFIND" => {
            let depth = headers
                .get("Depth")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("infinity")
                .to_string();
            propfind(pool, &user, username, &root, &abs, &rel, &depth).await
        }
        "GET" => serve(&abs, false).await,
        "HEAD" => serve(&abs, true).await,
        "PUT" => put(payload, pool, config, &user, username, &root, &abs).await,
        "MKCOL" => mkcol(pool, &user, &root, &abs).await,
        "DELETE" => delete(pool, &user, &root, &abs, &rel).await,
        "MOVE" => move_resource(req, pool, config, &user, &root, &abs, &rel).await,
        "COPY" => copy_resource(req, pool, config, &user, &root, &abs, &rel).await,
        "OPTIONS" => Ok(options()),
        _ => Err(AppError::NotFound(format!(
            "method {method} not supported on this server"
        ))),
    }
}

fn options() -> HttpResponse {
    HttpResponse::Ok()
        .insert_header(("DAV", "1, 2"))
        .insert_header((
            "Allow",
            "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND",
        ))
        .finish()
}

async fn serve(abs: &Path, head_only: bool) -> Result<HttpResponse, AppError> {
    let meta = std::fs::metadata(abs)
        .map_err(|_| AppError::NotFound(abs.display().to_string()))?;
    if meta.is_dir() {
        return Err(AppError::NotFound(format!(
            "{} is a directory (use PROPFIND)",
            abs.display()
        )));
    }

    let etag = storage::etag_of(abs).await?;
    let content_type = storage::mime_for(abs);
    let last_modified = storage::http_date(&meta);
    let mut response = HttpResponse::Ok();
    response
        .content_type(content_type)
        .insert_header(("ETag", etag))
        .insert_header(("Last-Modified", last_modified))
        .insert_header(("Content-Length", meta.len()));
    if head_only {
        return Ok(response.finish());
    }
    // Stream the file from disk; ReaderStream yields `Result<Bytes, io::Error>`.
    let file = tokio::fs::File::open(abs).await?;
    Ok(response.streaming(tokio_util::io::ReaderStream::new(file)))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Build one `<d:response>` propstat block for an entry.
async fn propstat(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    username: &str,
    abs: &Path,
) -> Result<String, AppError> {
    let rel = abs
        .strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string();
    let href = if rel.is_empty() {
        format!("/remote.php/dav/files/{username}/")
    } else {
        format!("/remote.php/dav/files/{username}/{}", xml_escape(&rel))
    };

    let meta = std::fs::metadata(abs)?;
    let is_dir = meta.is_dir();
    let etag = storage::etag_of(abs).await?;
    let size = if is_dir { 0 } else { meta.len() as i64 };
    let content_type = if is_dir {
        "httpd/unix-directory".to_string()
    } else {
        storage::mime_for(abs)
    };
    let perms = if is_dir { "RDNVWM" } else { "RDWVN" };
    let last_modified = storage::http_date(&meta);
    let file_id: Option<i64> = if rel.is_empty() {
        None
    } else {
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user.id)
            .bind(&rel)
            .fetch_optional(pool)
            .await?
    };
    let oc_fileid = match file_id {
        Some(id) => format!("<oc:fileid>{id}</oc:fileid>"),
        None => String::new(),
    };
    let resourcetype = if is_dir {
        "<d:resourcetype><d:collection/></d:resourcetype>"
    } else {
        "<d:resourcetype/>"
    };

    Ok(format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>\
         {resourcetype}\
         <d:getlastmodified>{last_modified}</d:getlastmodified>\
         <d:getcontentlength>{size}</d:getcontentlength>\
         <d:getcontenttype>{content_type}</d:getcontenttype>\
         <d:getetag>{etag}</d:getetag>\
         <oc:permissions>{perms}</oc:permissions>\
         <oc:size>{size}</oc:size>\
         {oc_fileid}\
         <oc:owner-id>{owner}</oc:owner-id>\
         </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
        owner = xml_escape(&user.username)
    ))
}

async fn propfind(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    username: &str,
    root: &Path,
    abs: &Path,
    rel: &str,
    depth: &str,
) -> Result<HttpResponse, AppError> {
    let depth_level: u32 = match depth {
        "0" => 0,
        _ => 1, // "1" and "infinity" both walk one level
    };

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\n",
    );
    xml.push_str(&propstat(pool, user, root, username, abs).await?);

    if depth_level >= 1 {
        let meta = std::fs::metadata(abs)?;
        if meta.is_dir() {
            let mut children: Vec<PathBuf> = std::fs::read_dir(abs)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect();
            children.sort();
            for child in children {
                xml.push_str(&propstat(pool, user, root, username, &child).await?);
            }
        }
    }
    xml.push_str("</d:multistatus>");

    // The files root itself has no files_metadata row; synthesize etag from disk.
    let _ = rel;
    Ok(HttpResponse::Ok()
        .content_type("application/xml; charset=utf-8")
        .body(xml))
}

async fn put(
    mut payload: actix_web::web::Payload,
    pool: &sqlx::SqlitePool,
    _config: &AppConfig,
    user: &UserRow,
    _username: &str,
    root: &Path,
    abs: &Path,
) -> Result<HttpResponse, AppError> {
    if abs.exists() && abs.is_dir() {
        return Err(AppError::Forbidden(format!(
            "cannot PUT onto directory {}",
            abs.display()
        )));
    }
    let parent = abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing parent directory".to_string()))?;
    // Auto-create parents (required for chunked-upload staging dirs).
    std::fs::create_dir_all(parent)?;

    let existed = abs.exists();
    let old_size = if existed {
        std::fs::metadata(abs).map(|m| m.len() as i64).unwrap_or(0)
    } else {
        0
    };

    // Stream the request body to disk, enforcing the quota mid-write.
    let mut file = std::fs::File::create(abs)?;
    let mut written: i64 = 0;
    while let Some(chunk) = payload.next().await {
        let chunk =
            chunk.map_err(|e| AppError::Internal(format!("request body error: {e}")))?;
        written += chunk.len() as i64;
        if user.quota_bytes >= 0 && user.used_bytes - old_size + written > user.quota_bytes {
            drop(file);
            let _ = std::fs::remove_file(abs);
            return Err(AppError::Forbidden(format!(
                "quota exceeded (limit {} bytes)",
                user.quota_bytes
            )));
        }
        use std::io::Write;
        file.write_all(&chunk)?;
    }
    drop(file);

    storage::sync_entry(pool, &user.id, root, abs).await?;
    storage::recompute_used_bytes(pool, &user.id, root).await?;

    let etag = storage::etag_of(abs).await?;
    let mut response = if existed {
        HttpResponse::NoContent()
    } else {
        HttpResponse::Created()
    };
    Ok(response.insert_header(("ETag", etag)).finish())
}

async fn mkcol(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
) -> Result<HttpResponse, AppError> {
    if abs.exists() {
        return Err(AppError::Forbidden(format!(
            "{} already exists",
            abs.display()
        )));
    }
    let parent = abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing parent directory".to_string()))?;
    if !parent.exists() {
        return Err(AppError::NotFound(format!(
            "parent directory '{}' does not exist (MKCOL it first)",
            parent.display()
        )));
    }
    std::fs::create_dir(abs)?;
    storage::sync_entry(pool, &user.id, root, abs).await?;
    Ok(HttpResponse::Created().finish())
}

async fn delete(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    rel: &str,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden("cannot delete the files root".to_string()));
    }
    let meta = std::fs::metadata(abs)
        .map_err(|_| AppError::NotFound(abs.display().to_string()))?;
    if meta.is_dir() {
        std::fs::remove_dir_all(abs)?;
    } else {
        std::fs::remove_file(abs)?;
    }
    storage::remove_metadata(pool, &user.id, rel).await?;
    // Refresh the parent directory's etag after the subtree change.
    if let Some(parent_rel) = Path::new(rel).parent() {
        let parent_rel = parent_rel.to_string_lossy().to_string();
        if !parent_rel.is_empty() {
            let parent_abs = root.join(&parent_rel);
            if parent_abs.exists() {
                storage::sync_entry(pool, &user.id, root, &parent_abs).await?;
            }
        }
    }
    storage::recompute_used_bytes(pool, &user.id, root).await?;
    Ok(HttpResponse::NoContent().finish())
}

/// Parse the `Destination` header into (target_username, user-relative path).
fn parse_destination(req: &HttpRequest, username: &str) -> Result<(String, String), AppError> {
    let dest = req
        .headers()
        .get("Destination")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            AppError::BadRequest("MOVE/COPY requires a Destination header".to_string())
        })?;

    // Accept absolute URIs or bare paths.
    let path = if let Some(idx) = dest.find("://") {
        dest[idx + 3..]
            .find('/')
            .map(|slash| dest[idx + 3 + slash..].to_string())
            .unwrap_or_default()
    } else {
        dest.to_string()
    };

    for prefix in ["/remote.php/dav/files/", "/remote.php/dav/uploads/"] {
        if let Some(idx) = path.find(prefix) {
            let remainder = &path[idx + prefix.len()..];
            let mut parts = remainder.splitn(2, '/');
            let target_user = parts.next().unwrap_or(username).to_string();
            let rel = parts.next().unwrap_or("").to_string();
            return Ok((target_user, storage::percent_decode(&rel)));
        }
    }
    Ok((
        username.to_string(),
        storage::percent_decode(path.trim_matches('/')),
    ))
}

async fn move_resource(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    rel: &str,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden("cannot move the files root".to_string()));
    }
    let (target_user, dest_rel) = parse_destination(&req, &user.username)?;
    if target_user != user.username {
        return Err(AppError::Forbidden(format!(
            "cannot move across users (target: {target_user})"
        )));
    }
    let meta = std::fs::metadata(abs)
        .map_err(|_| AppError::NotFound(abs.display().to_string()))?;
    let is_dir = meta.is_dir();

    let dest_abs = storage::resolve_within_root(config, &user.username, &dest_rel)?;
    let dest_parent = dest_abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing destination parent".to_string()))?;
    std::fs::create_dir_all(dest_parent)?;

    // Chunked-upload completion: an uploads/ staging directory is moved to
    // its final destination by concatenating the numbered parts in order.
    if rel.starts_with("uploads/") && is_dir {
        let mut parts: Vec<PathBuf> = std::fs::read_dir(abs)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        parts.sort_by(|a, b| {
            let an = a.file_name().unwrap_or_default().to_string_lossy().to_string();
            let bn = b.file_name().unwrap_or_default().to_string_lossy().to_string();
            let (a_num, b_num) = (an.parse::<u64>().ok(), bn.parse::<u64>().ok());
            match (a_num, b_num) {
                (Some(x), Some(y)) => x.cmp(&y),
                _ => an.cmp(&bn),
            }
        });
        if parts.is_empty() {
            return Err(AppError::NotFound("empty upload".to_string()));
        }
        let mut dest_file = std::fs::File::create(&dest_abs)?;
        for part in parts {
            let mut part_file = std::fs::File::open(&part)?;
            std::io::copy(&mut part_file, &mut dest_file)?;
        }
        drop(dest_file);
        std::fs::remove_dir_all(abs)?;

        storage::sync_entry(pool, &user.id, root, &dest_abs).await?;
        if let Some(parent_rel) = Path::new(&dest_rel).parent() {
            let parent_abs = root.join(parent_rel.to_string_lossy().to_string());
            if parent_abs.exists() {
                storage::sync_entry(pool, &user.id, root, &parent_abs).await?;
            }
        }
        storage::recompute_used_bytes(pool, &user.id, root).await?;
        return Ok(HttpResponse::Created().finish());
    }

    if dest_abs.exists() {
        if is_dir && dest_abs.is_dir() {
            return Err(AppError::Conflict(
                "destination directory already exists".to_string(),
            ));
        }
        // File over file: allowed (overwrite).
    }

    std::fs::rename(abs, &dest_abs)?;

    storage::remove_metadata(pool, &user.id, rel).await?;
    storage::sync_entry(pool, &user.id, root, &dest_abs).await?;
    if is_dir {
        storage::sync_tree(pool, &user.id, root).await?;
    }
    if let Some(parent_rel) = Path::new(rel).parent() {
        let parent_rel = parent_rel.to_string_lossy().to_string();
        if !parent_rel.is_empty() {
            let parent_abs = root.join(&parent_rel);
            if parent_abs.exists() {
                storage::sync_entry(pool, &user.id, root, &parent_abs).await?;
            }
        }
    }
    Ok(HttpResponse::Created().finish())
}

async fn copy_resource(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    rel: &str,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden("cannot copy the files root".to_string()));
    }
    let (target_user, dest_rel) = parse_destination(&req, &user.username)?;
    if target_user != user.username {
        return Err(AppError::Forbidden(format!(
            "cannot copy across users (target: {target_user})"
        )));
    }
    let meta = std::fs::metadata(abs)
        .map_err(|_| AppError::NotFound(abs.display().to_string()))?;
    let is_dir = meta.is_dir();

    let dest_abs = storage::resolve_within_root(config, &user.username, &dest_rel)?;
    let dest_parent = dest_abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing destination parent".to_string()))?;
    if !dest_parent.exists() {
        return Err(AppError::NotFound(format!(
            "destination parent '{}' does not exist",
            dest_parent.display()
        )));
    }
    if dest_abs.exists() {
        return Err(AppError::Conflict(format!(
            "destination '{}' already exists",
            dest_rel
        )));
    }

    // Recursive copy on disk.
    fn copy_tree(src: &Path, dst: &Path) -> Result<(), AppError> {
        let meta = std::fs::metadata(src)?;
        if meta.is_dir() {
            std::fs::create_dir_all(dst)?;
            for entry in std::fs::read_dir(src)?.filter_map(|e| e.ok()) {
                let child_src = entry.path();
                let child_dst = dst.join(entry.file_name());
                copy_tree(&child_src, &child_dst)?;
            }
        } else {
            std::fs::copy(src, dst)?;
        }
        Ok(())
    }
    copy_tree(abs, &dest_abs)?;

    storage::sync_entry(pool, &user.id, root, &dest_abs).await?;
    if is_dir {
        storage::sync_tree(pool, &user.id, root).await?;
    }
    storage::recompute_used_bytes(pool, &user.id, root).await?;
    Ok(HttpResponse::Created().finish())
}