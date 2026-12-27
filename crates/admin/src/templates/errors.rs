//! The admin UI's not-found page.
//!
//! The page every 404 answers with. It is a **page**, not a bare
//! fragment: an operator who mistypes a URL — or follows a stale link
//! — gets the shell and the sidebar, so the way back is one click away
//! (issue #426).

use askama::Template;

use crate::i18n::Lang;

/// The 404 page.
#[derive(Template)]
#[template(path = "pages/404.html")]
pub struct NotFoundTemplate {
    /// The message that names what was not found.
    pub message: String,
    /// No destination of the sidebar is current on this page.
    pub active_nav: &'static str,
    /// The interface language this page is rendered in.
    pub lang: Lang,
}
