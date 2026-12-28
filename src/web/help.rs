//! Help center: the anchor-navigable, filterable documentation page
//! (`GET /help`, WEBUI-OVERHAUL plan A10).
//!
//! Static content only — the single DB touch is the auth lookup — so the
//! whole page renders from one template with the shared `base.html`
//! chrome. The plan's eight sections live in `templates/help.html`; each
//! is an `<section id="…">` anchor plus a `data-help-topics` attribute
//! the client-side filter (Alpine, registered in the page's
//! `{% block scripts %}`) matches against.
use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;

use crate::{
    auth::extractor::authenticate_ui,
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, ui_auth_error},
};

#[derive(Template)]
#[template(path = "help.html")]
struct HelpTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
}

/// `GET /help`
pub async fn show(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let user = match authenticate_ui(req.headers(), pool.get_ref(), config.get_ref()).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            let err = AppError::Unauthorized("login required".to_string());
            return ui_auth_error(err, &req);
        }
        Err(err) => return ui_auth_error(err, &req),
    };
    render(HelpTemplate {
        page: PageContext::from_user_with_config(&user, "help", &config),
    })
}
