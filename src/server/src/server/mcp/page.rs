//! The consent page a user sees when a connector asks to read their budget.
//!
//! Plain HTML with no script, so it works under a policy that allows none.
//! Every value written into it is escaped.

use super::scopes::Access;

/// What the page shows and what its form posts back.
pub struct ConsentPage<'a> {
    /// The authorization request's parameters, carried as hidden fields.
    pub params: &'a [(&'a str, String)],
    /// The most the client asked for: making changes is a choice only when it asked to.
    pub offered: Access,
    /// The access picked on the page.
    pub chosen: Access,
    pub client_name: &'a str,
    /// Where the browser goes back to with the code (`config::redirect_destination`).
    pub redirect_host: &'a str,
    /// How many days the access lasts.
    pub lifetime_days: i64,
    /// Why the last attempt failed.
    pub error: Option<&'a str>,
    /// Whether single sign-on is on: the page then offers to sign in with it.
    pub sso: bool,
}

pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The app's palette (`src/client/components/App/variables.css`).
const STYLE: &str = ":root{color-scheme:dark;--bg:#191919;--panel:#222;--divider:#474747;--textDim:#a3a3a3;\
--text:#d1d1d1;--textStrong:#e8e8e8;--orange:#f86828;--blue:#4a90d9}\
body{font-family:system-ui,sans-serif;background:var(--bg);color:var(--text);margin:0;display:flex;\
min-height:100vh;align-items:center;justify-content:center;padding:16px;box-sizing:border-box}\
main{background:var(--panel);border-radius:12px;padding:24px;max-width:420px;width:100%;box-sizing:border-box;\
border:1px solid var(--divider)}h1{font-size:20px;margin:0 0 16px;color:var(--textStrong)}p{line-height:1.5}\
a{color:var(--blue)}.error{color:var(--orange)}.muted{color:var(--textDim);font-size:14px}\
.actions{display:flex;flex-direction:row-reverse;gap:8px;margin-top:20px}button{flex:1;padding:10px;\
border-radius:6px;border:1px solid var(--divider);font-size:16px;cursor:pointer;background:var(--panel);\
color:var(--text)}button[value=allow]{background:var(--blue);color:#fff;border-color:var(--blue)}\
.alt{display:flex;margin-top:8px}button.sso{background:var(--panel);color:var(--text);border-color:var(--divider)}\
fieldset{border:0;padding:0;margin:0}legend{padding:0;margin-bottom:4px}label{display:flex;gap:10px;\
align-items:flex-start;padding:8px 0;line-height:1.4;cursor:pointer}input[type=radio]{margin:3px 0 0;\
width:18px;height:18px;flex:none;accent-color:var(--blue)}";

/// What a connection that may read can see.
const READS: &str = "your accounts and balances, transactions, budgets and investment holdings, including those \
shared with you";

fn document(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
         content=\"width=device-width,initial-scale=1\"><meta name=\"referrer\" content=\"no-referrer\">\
         <title>{}</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>",
        escape(title)
    )
}

/// One choice of access on the consent page.
fn access_choice(value: &str, picked: bool, label: &str, detail: &str) -> String {
    format!(
        "<label><input type=\"radio\" name=\"access\" value=\"{}\"{}><span><strong>{}</strong>: {}</span></label>",
        escape(value),
        if picked { " checked" } else { "" },
        escape(label),
        escape(detail)
    )
}

pub fn render_consent(page: &ConsentPage) -> String {
    let mut body = String::new();
    if page.offered.can_write() {
        body.push_str(&format!("<h1>Allow {} to read and change your budget?</h1>", escape(page.client_name)));
        body.push_str(&format!("<p>It asks to read {READS}, and to make changes. Choose what to allow.</p>"));
    } else {
        body.push_str(&format!("<h1>Allow {} to read your budget?</h1>", escape(page.client_name)));
        body.push_str(&format!("<p>It will be able to read {READS}. It cannot change anything.</p>"));
    }
    body.push_str("<form method=\"post\" action=\"/oauth/authorize\">");
    for (name, value) in page.params {
        body.push_str(&format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", escape(name), escape(value)));
    }
    if page.offered.can_write() {
        body.push_str("<fieldset><legend>It can:</legend>");
        body.push_str(&access_choice("read", !page.chosen.can_write(), "Read only", "it cannot change anything"));
        body.push_str(&access_choice(
            "write",
            page.chosen.can_write(),
            "Read and change",
            "it can also set a transaction's category, budget and memo, and add and change budgets, sections and categories, as you can in the app",
        ));
        body.push_str("</fieldset>");
    }
    // Any app can register and call itself anything; where the access goes
    // is what the user can check.
    body.push_str(&format!(
        "<p>Access goes to <strong>{}</strong>. Allow only if you started connecting from there: an app \
         can give itself any name.</p>",
        escape(page.redirect_host)
    ));
    if let Some(error) = page.error {
        body.push_str(&format!("<p class=\"error\" role=\"alert\">{}</p>", escape(error)));
    }
    body.push_str(
        "<p class=\"muted\">Allow uses your Budget sign-in in this browser. If you are not signed in, it takes \
         you to sign in first, then back here.</p>",
    );
    body.push_str(&format!(
        "<p class=\"muted\">Access lasts {} days. It is listed under API keys in Settings, where you can \
         revoke it sooner.</p>",
        page.lifetime_days
    ));
    body.push_str(
        // Allow comes first, so it is the form's default button; the row is
        // laid out reversed to show Cancel on the left.
        "<div class=\"actions\"><button type=\"submit\" name=\"decision\" value=\"allow\">Allow</button>\
         <button type=\"submit\" name=\"decision\" value=\"deny\">Cancel</button></div>",
    );
    if page.sso {
        // Signs in through single sign-on, even where someone is signed in,
        // and comes back to this page.
        body.push_str(
            "<div class=\"alt\"><button type=\"submit\" class=\"sso\" formaction=\"/oauth/authorize?via=sso\" \
             name=\"decision\" value=\"allow\">Sign in with SSO</button></div>",
        );
    }
    body.push_str("</form>");
    document("Connect to Budget", &body)
}

/// A page for a request that cannot be sent back to its client.
pub fn render_error(message: &str) -> String {
    document(
        "Cannot connect",
        &format!("<h1>This connection request is not valid</h1><p class=\"error\">{}</p>", escape(message)),
    )
}

/// A page for an invalid request from a client this site may not send the
/// browser back to unasked: it names where the client is and links there, so
/// going back is the user's choice.
pub fn render_refusal(message: &str, destination: &str, href: &str) -> String {
    document(
        "Cannot connect",
        &format!(
            "<h1>This connection request is not valid</h1><p class=\"error\">{}</p><p class=\"muted\">The app that \
             asked is at {}. <a href=\"{}\" rel=\"noreferrer\">Go back to it</a> to tell it so.</p>",
            escape(message),
            escape(destination),
            escape(href)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page<'a>(params: &'a [(&'a str, String)], error: Option<&'a str>) -> ConsentPage<'a> {
        ConsentPage {
            params,
            offered: Access::Read,
            chosen: Access::Read,
            client_name: "Claude",
            redirect_host: "claude.ai",
            lifetime_days: 30,
            error,
            sso: false,
        }
    }

    #[test]
    fn values_are_escaped() {
        let params = [("state", "\"><script>alert(1)</script>".to_string())];
        let html = render_consent(&ConsentPage {
            client_name: "<b>Claude</b>",
            redirect_host: "a&b<i>",
            ..page(&params, Some("<i>bad</i>"))
        });
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<b>Claude"));
        assert!(!html.contains("<i>"));
        assert!(html.contains("value=\"&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""));
        assert!(html.contains("Allow &lt;b&gt;Claude&lt;/b&gt; to read your budget?"));
        assert!(html.contains("<strong>a&amp;b&lt;i&gt;</strong>"));
        assert!(html.contains("<p class=\"error\" role=\"alert\">&lt;i&gt;bad&lt;/i&gt;</p>"));
        assert!(render_error("<x>").contains("<p class=\"error\">&lt;x&gt;</p>"));
        let refusal = render_refusal("<x>", "a<b", "https://c.example/cb?error=x&state=\"><script>");
        assert!(!refusal.contains("<script>") && !refusal.contains("a<b"));
        assert!(refusal.contains("<p class=\"error\">&lt;x&gt;</p>"));
        assert!(refusal.contains("<a href=\"https://c.example/cb?error=x&amp;state=&quot;&gt;&lt;script&gt;\" rel=\"noreferrer\">"));
        assert_eq!(escape("'&\""), "&#39;&amp;&quot;");
    }

    #[test]
    fn allow_is_the_default_button_and_the_form_posts_back() {
        let html = render_consent(&page(&[], None));
        let first_submit = html.find("type=\"submit\"").unwrap();
        assert!(html[first_submit..].starts_with("type=\"submit\" name=\"decision\" value=\"allow\""));
        assert!(html.contains("<form method=\"post\" action=\"/oauth/authorize\">"));
        assert!(!html.contains("role=\"alert\""));
        assert!(html.contains("Access lasts 30 days."));
    }

    #[test]
    fn every_parameter_is_carried() {
        let params = [("client_id", "c".to_string()), ("state", "s".to_string())];
        let html = render_consent(&page(&params, None));
        assert!(html.contains("<input type=\"hidden\" name=\"client_id\" value=\"c\"><input type=\"hidden\" name=\"state\" value=\"s\">"));
    }

    #[test]
    fn reading_alone_is_no_choice() {
        let html = render_consent(&page(&[], None));
        assert!(html.contains("<h1>Allow Claude to read your budget?</h1>"));
        assert!(html.contains("It cannot change anything.</p>"));
        assert!(!html.contains("<fieldset>") && !html.contains("type=\"radio\""));
    }

    #[test]
    fn making_changes_is_a_choice_inside_the_form_picked_as_given() {
        for (chosen, read, write) in [(Access::Read, " checked", ""), (Access::ReadWrite, "", " checked")] {
            let html = render_consent(&ConsentPage { offered: Access::ReadWrite, chosen, ..page(&[], None) });
            assert!(html.contains("<h1>Allow Claude to read and change your budget?</h1>"));
            assert!(html.contains(&format!(
                "<fieldset><legend>It can:</legend>\
                 <label><input type=\"radio\" name=\"access\" value=\"read\"{read}><span><strong>Read only</strong>: \
                 it cannot change anything</span></label>\
                 <label><input type=\"radio\" name=\"access\" value=\"write\"{write}><span><strong>Read and change</strong>: \
                 it can also set a transaction&#39;s category, budget and memo, and add and change budgets, sections and categories, as you can in the app</span></label></fieldset>"
            )));
            let (form, fieldset, buttons) =
                (html.find("<form").unwrap(), html.find("<fieldset>").unwrap(), html.find("<div class=\"actions\">").unwrap());
            assert!(form < fieldset && fieldset < buttons);
        }
    }

    #[test]
    fn single_sign_on_is_offered_only_while_it_is_on_after_allow_and_cancel() {
        assert!(!render_consent(&page(&[], None)).contains("Sign in with SSO"));
        let html = render_consent(&ConsentPage { sso: true, ..page(&[], None) });
        let sso = html.find("Sign in with SSO").unwrap();
        assert!(html.contains(
            "<div class=\"alt\"><button type=\"submit\" class=\"sso\" formaction=\"/oauth/authorize?via=sso\" \
             name=\"decision\" value=\"allow\">Sign in with SSO</button></div></form>"
        ));
        // Allow stays the first button, so the form's default.
        let first_submit = html.find("type=\"submit\"").unwrap();
        assert!(html[first_submit..].starts_with("type=\"submit\" name=\"decision\" value=\"allow\">Allow"));
        assert!(html.find("value=\"deny\"").unwrap() < sso);
    }
}
