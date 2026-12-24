//! WebDAV `PROPPATCH` (CS2): toggling `oc:favorite` on indexed files.
//!
//! Only `oc:favorite` is writable; every other property answers 403 in its
//! own propstat (the standard DAV way to say "read-only"), so a client
//! probing properties never gets a blanket failure. A PROPPATCH against a
//! path with no index row is a 404.
use actix_web::HttpResponse;
use quick_xml::events::Event;
use quick_xml::reader::Reader;

use crate::auth::users::UserRow;
use crate::error::AppError;

/// One `<set>`/`<remove>` operation on a property.
struct Operation {
    set: bool,
    /// Local name of the property element (`favorite`, `displayname`, …).
    name: String,
    /// Text content (empty for `<remove>`).
    value: String,
}

/// Parse a `d:propertyupdate` body.
fn parse_propertyupdate(body: &[u8]) -> Result<Vec<Operation>, AppError> {
    if body.trim_ascii().is_empty() {
        return Err(AppError::BadRequest("empty PROPPATCH body".to_string()));
    }
    let mut reader = Reader::from_reader(std::io::Cursor::new(body));
    reader.config_mut().trim_text(true);
    let mut buf: Vec<u8> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut ops: Vec<Operation> = Vec::new();
    // Element directly inside `<prop>` whose text is being collected.
    let mut pending: Option<(bool, String)> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = local_name(e.name());
                if stack.is_empty() && local != "propertyupdate" {
                    return Err(AppError::BadRequest(format!(
                        "expected d:propertyupdate, got <{local}>"
                    )));
                }
                if stack.last().is_some_and(|s| s == "prop") {
                    let set = stack.iter().any(|s| s == "set");
                    pending = Some((set, local.clone()));
                }
                stack.push(local);
            }
            Ok(Event::Empty(e)) => {
                let local = local_name(e.name());
                if stack.last().is_some_and(|s| s == "prop") {
                    let set = stack.iter().any(|s| s == "set");
                    ops.push(Operation {
                        set,
                        name: local,
                        value: String::new(),
                    });
                }
            }
            Ok(Event::End(e)) => {
                let local = local_name(e.name());
                if pending.as_ref().is_some_and(|(_, name)| *name == local) {
                    pending = None;
                }
                if stack.last().is_some_and(|s| s == &local) {
                    stack.pop();
                }
            }
            Ok(Event::Text(e)) => {
                let text = e.xml10_content().trim().to_string();
                if !text.is_empty()
                    && let Some((set, name)) = pending.take()
                {
                    ops.push(Operation {
                        set,
                        name,
                        value: text,
                    });
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(AppError::BadRequest(format!("malformed XML: {err}"))),
            _ => {}
        }
    }
    Ok(ops)
}

/// Local name of a qualified element (`d:href` → `href`).
fn local_name(name: quick_xml::name::QName) -> String {
    name.local_name().into_inner().to_string()
}

/// Handle a `PROPPATCH` request on the files tree.
pub(crate) async fn handle(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    username: &str,
    rel: &str,
    body: &[u8],
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::NotFound(
            "no resource at the files root".to_string(),
        ));
    }
    let ops = parse_propertyupdate(body)?;
    let exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user.id)
            .bind(rel)
            .fetch_optional(pool)
            .await?;
    if exists.is_none() {
        return Err(AppError::NotFound(format!("no such resource: {rel}")));
    }
    let href = format!("/remote.php/dav/files/{username}/{rel}");
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n\
         <d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\n",
    );
    for op in &ops {
        let status = if op.name == "favorite" {
            let value = if op.set {
                match op.value.as_str() {
                    "1" => Some(1),
                    "0" => Some(0),
                    _ => None,
                }
            } else {
                Some(0)
            };
            match value {
                Some(v) => {
                    sqlx::query(
                        "UPDATE files_metadata SET favorite = ? WHERE user_id = ? AND rel_path = ?",
                    )
                    .bind(v)
                    .bind(&user.id)
                    .bind(rel)
                    .execute(pool)
                    .await?;
                    "HTTP/1.1 200 OK"
                }
                None => "HTTP/1.1 400 Bad Request",
            }
        } else {
            "HTTP/1.1 403 Forbidden"
        };
        xml.push_str(&format!(
            "<d:response><d:href>{}</d:href><d:propstat><d:prop><oc:{} /></d:prop> \
             <d:status>{status}</d:status></d:propstat></d:response>\n",
            xml_escape(&href),
            op.name,
        ));
    }
    xml.push_str("</d:multistatus>");
    let mut response = HttpResponse::Ok();
    response.status(actix_web::http::StatusCode::MULTI_STATUS);
    Ok(response
        .content_type("application/xml; charset=utf-8")
        .body(xml))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
