//! `POST /client-error`: frontend error reports, forwarded to the alarm.

use crate::js::{js_slice_start, Json};
use crate::server::alarm::{send_alarm, Alarm};
use crate::server::logger;
use crate::server::rate_limit::CLIENT_ERROR_RATE_LIMITER;
use crate::server::route::{ApiResponse, Ctx, HandlerResult, Route};

async fn post_client_error(ctx: &mut Ctx) -> HandlerResult {
    CLIENT_ERROR_RATE_LIMITER.consume(&ctx.req.ip, 1);

    // The body is absent without a JSON content type, when the JSON does not
    // parse, or for a literal null: the report still goes through.
    let field = |name: &str| -> Option<String> {
        match &ctx.req.body {
            Some(Json::Object(body)) => body.get(name).and_then(|v| v.as_str()).map(str::to_string),
            _ => None,
        }
    };
    let message = field("message").unwrap_or_else(|| "(no message)".to_string());
    let stack = field("stack").unwrap_or_default();
    let url = field("url").unwrap_or_default();

    logger::error("Client error reported", Some(&crate::ctx! { "url": url, "message": message }), None);

    // A dedicated cooldown bucket per user, so client report volume is not charged to
    // the server-side alarm sources and one user's reports do not suppress another's.
    let user_id = ctx.user().map(|u| u.user_id.as_str()).unwrap_or("anon");
    let mut alarm = Alarm::error("client.js_error", "Client JS Error").with_key(format!("client-error:{user_id}"));
    let mut lines = Vec::new();
    if !url.is_empty() {
        lines.push(format!("**URL:** {url}"));
        alarm = alarm.with_field("url", url);
    }
    lines.push(format!("**Message:** {message}"));
    if !stack.is_empty() {
        lines.push(format!("```\n{}\n```", js_slice_start(&stack, 1000)));
    }
    let detail = if stack.is_empty() { message } else { format!("{message}\n{stack}") };
    send_alarm(alarm.with_detail(detail).with_description(lines.join("\n"))).await;

    Ok(ApiResponse::success().into())
}

pub fn routes() -> Vec<Route> {
    vec![crate::route!("POST", "/client-error", post_client_error)]
}
