//! The few pages a person sees while signing in.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "
  :root{color-scheme:light dark;--bg:#f6f6f4;--fg:#1c1c1a;--muted:#6b6b66;--card:#fff;--line:#dcdcd6;--accent:#1c1c1a;--accent-fg:#fff}
  @media (prefers-color-scheme:dark){:root{--bg:#161614;--fg:#ececE8;--muted:#9a9a93;--card:#202020;--line:#35352f;--accent:#ececE8;--accent-fg:#161614}}
  body{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--fg);font:16px/1.5 system-ui,sans-serif}
  main{box-sizing:border-box;width:min(28rem,100% - 2rem);padding:1.75rem;background:var(--card);border:1px solid var(--line);border-radius:12px}
  h1{font-size:1.2rem;margin:0 0 .75rem}p{margin:.5rem 0}.muted{color:var(--muted);font-size:.9rem}
  .row{display:flex;gap:.75rem;margin-top:1.5rem}
  button{flex:1;font:inherit;padding:.6rem 1rem;border-radius:8px;border:1px solid var(--line);background:transparent;color:var(--fg);cursor:pointer}
  button.allow{background:var(--accent);color:var(--accent-fg);border-color:var(--accent)}
  code{word-break:break-all}";

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let title = escape(title);
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>"
    );
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // Not `no-referrer`: that would make the consent form arrive with `Origin: null`.
            (header::REFERRER_POLICY, "same-origin"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
        ],
        html,
    )
        .into_response()
}

pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    let body = format!("<h1>Something went wrong</h1><p>{}</p>", escape(message));
    page(status, "switchboard", &body)
}

pub(crate) fn access_required() -> Response {
    page(
        StatusCode::FORBIDDEN,
        "Access required",
        "<h1>Sign-in required</h1><p>This page must be opened through Cloudflare Access, with an account that is on the allow list.</p><p class=\"muted\">Start the connection again from your MCP client, and sign in when Cloudflare asks.</p>",
    )
}

pub(super) struct Consent<'a> {
    pub client_name: &'a str,
    pub redirect_host: &'a str,
    pub server_host: &'a str,
    /// The host describing a client that is known by a URL.
    pub published_by: Option<&'a str>,
    /// Whether the answer goes to a program on the computer the person is using.
    pub to_this_computer: bool,
    pub email: &'a str,
    pub pending: &'a str,
    pub csrf: &'a str,
}

pub(super) fn consent(v: &Consent) -> Response {
    let label = if v.client_name.is_empty() {
        v.redirect_host
    } else {
        v.client_name
    };
    let mut detail = String::new();
    if let Some(host) = v.published_by {
        detail += &format!(
            "<p class=\"muted\">Described by <code>{}</code></p>",
            escape(host)
        );
    }
    detail += &format!(
        "<p class=\"muted\">Returns to <code>{}</code>{}</p>",
        escape(v.redirect_host),
        if v.to_this_computer {
            ", a program on the computer you are using now. Any program there could be asking."
        } else {
            ""
        }
    );
    let body = format!(
        "<h1>Allow {} to use switchboard on {}?</h1>
<p>If you allow it, this program can run agents as you on the computer that runs switchboard.</p>
<p>Signed in as <strong>{}</strong></p>{detail}
<form method=\"post\" action=\"/authorize\">
<input type=\"hidden\" name=\"pending\" value=\"{}\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">
<div class=\"row\"><button name=\"decision\" value=\"deny\" type=\"submit\">Deny</button><button class=\"allow\" name=\"decision\" value=\"allow\" type=\"submit\">Allow</button></div>
</form>",
        escape(label),
        escape(v.server_host),
        escape(v.email),
        escape(v.pending),
        escape(v.csrf),
    );
    page(StatusCode::OK, "Authorize switchboard", &body)
}
