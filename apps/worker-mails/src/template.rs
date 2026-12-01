//! Email template rendering, matching `Appwrite\Template\Template`, `Utopia\Http\View`,
//! `Appwrite\Alert\Unsubscribe::link`, and `Appwrite\Platform\Workers\Mails`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

/// Maximum preview text length padded with invisible whitespace (`Mails::$previewMaxLen`).
const PREVIEW_MAX_LEN: usize = 150;
/// Zero-width non-joiner + no-break space (`Mails::$whitespaceCodes`).
const WHITESPACE_CODES: &str = "&#x200C;&nbsp;";

/// Embedded CE email templates so the binary also works without `/usr/src/code` on disk.
const EMBEDDED_TEMPLATES: &[(&str, &str)] = &[
    ("email-base.tpl", include_str!("../../../app/config/locale/templates/email-base.tpl")),
    ("email-base-styled.tpl", include_str!("../../../app/config/locale/templates/email-base-styled.tpl")),
    ("email-inner-base.tpl", include_str!("../../../app/config/locale/templates/email-inner-base.tpl")),
    ("email-alert.tpl", include_str!("../../../app/config/locale/templates/email-alert.tpl")),
    ("email-certificate-failed.tpl", include_str!("../../../app/config/locale/templates/email-certificate-failed.tpl")),
    ("email-domain-verified.tpl", include_str!("../../../app/config/locale/templates/email-domain-verified.tpl")),
    ("email-export-failed.tpl", include_str!("../../../app/config/locale/templates/email-export-failed.tpl")),
    ("email-magic-url.tpl", include_str!("../../../app/config/locale/templates/email-magic-url.tpl")),
    ("email-mfa-challenge.tpl", include_str!("../../../app/config/locale/templates/email-mfa-challenge.tpl")),
    ("email-otp.tpl", include_str!("../../../app/config/locale/templates/email-otp.tpl")),
    ("email-session-alert.tpl", include_str!("../../../app/config/locale/templates/email-session-alert.tpl")),
    ("email-smtp-test.tpl", include_str!("../../../app/config/locale/templates/email-smtp-test.tpl")),
    ("email-webhook-failed.tpl", include_str!("../../../app/config/locale/templates/email-webhook-failed.tpl")),
];

/// Rendered subject and HTML body ready to hand to an email transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedMail {
    pub subject: String,
    pub body: String,
}

/// Parameters for rendering a queued mail payload.
pub struct RenderInput<'a> {
    pub subject: &'a str,
    pub body: &'a str,
    pub preview: &'a str,
    pub body_template: &'a str,
    pub variables: &'a BTreeMap<String, String>,
    pub host: &'a str,
    pub year: &'a str,
}

/// Render subject, heading, inner body, preview, and outer `bodyTemplate` in the exact order
/// `Appwrite\Platform\Workers\Mails::action()` does.
pub fn render_mail(input: &RenderInput<'_>) -> Result<RenderedMail, String> {
    render_mail_with_loader(input, load_ce_template)
}

/// Same as [`render_mail`] with a custom template loader (for Cloud templates or tests).
pub fn render_mail_with_loader<F>(input: &RenderInput<'_>, load_template: F) -> Result<RenderedMail, String>
where
    F: Fn(&str) -> Result<String, String>,
{
    let mut vars = input.variables.clone();
    vars.insert("host".to_owned(), input.host.to_owned());
    vars.insert("year".to_owned(), input.year.to_owned());

    if input.subject.is_empty() {
        return Err("Empty string".to_owned());
    }
    let subject_params = build_params(&vars, false);
    let subject = strip_tags(&render_string(input.subject, &subject_params, false));

    let heading = match vars.get("heading").map(String::as_str) {
        Some(raw) if !raw.is_empty() => {
            let heading_params = build_params(&vars, false);
            render_string(raw, &heading_params, true)
        }
        _ => subject.clone(),
    };
    vars.insert("subject".to_owned(), subject.clone());
    vars.insert("heading".to_owned(), heading);

    let inner_body = if !input.body.is_empty() {
        let mut body_params = build_params(&vars, true);
        add_rich_text_params(&mut body_params);
        render_string(input.body, &body_params, true)
    } else {
        String::new()
    };

    let template_source = if input.body_template.is_empty() {
        load_template("email-base.tpl")?
    } else {
        load_template(input.body_template)?
    };

    let mut outer_params = build_params(&vars, true);
    outer_params.insert("{{body}}".to_owned(), inner_body);
    add_rich_text_params(&mut outer_params);
    let unsubscribe_url = vars.get("unsubscribeUrl").map(String::as_str).unwrap_or("");
    outer_params.insert("{{unsubscribeLink}}".to_owned(), unsubscribe_link(unsubscribe_url));

    let mut preview_rendered = String::new();
    let mut preview_whitespace = String::new();
    if !input.preview.is_empty() {
        let preview_params = build_params(&vars, false);
        preview_rendered = strip_tags(&render_string(input.preview, &preview_params, false));
        let preview_len = preview_rendered.chars().count();
        if preview_len < PREVIEW_MAX_LEN {
            preview_whitespace = WHITESPACE_CODES.repeat((PREVIEW_MAX_LEN - preview_len) / 2);
        }
    }
    outer_params.insert("{{preview}}".to_owned(), htmlspecialchars(&preview_rendered));
    outer_params.insert("{{previewWhitespace}}".to_owned(), preview_whitespace);

    let body = strtr(&template_source, &outer_params);
    Ok(RenderedMail { subject, body })
}

/// Convert JSON `variables` object into string values as PHP's `Template::setParam` / `strtr` sees them.
pub fn extract_variables(value: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
    let mut vars = BTreeMap::new();
    let Some(map) = value.and_then(Value::as_object) else {
        return Ok(vars);
    };
    for (key, val) in map {
        if key.contains('.') {
            return Err("$key can't contain a dot \".\" character".to_owned());
        }
        vars.insert(key.clone(), json_to_php_string(val));
    }
    Ok(vars)
}

/// Scalar JSON value as PHP's `(string)` cast produces it.
pub fn json_to_php_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                php_std::number::to_string(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::Bool(true) => "1".to_owned(),
        _ => String::new(),
    }
}

/// Load a CE template from disk when readable, falling back to the embedded copy by basename.
pub fn load_ce_template(path: &str) -> Result<String, String> {
    if let Ok(content) = std::fs::read_to_string(path) {
        return Ok(content);
    }
    if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
        for &(embedded_name, content) in EMBEDDED_TEMPLATES {
            if embedded_name == name {
                return Ok(content.to_owned());
            }
        }
    }
    Err(format!("{path} view template is not readable."))
}

/// Footer cells for `{{unsubscribeLink}}` (`Appwrite\Alert\Unsubscribe::link`).
pub fn unsubscribe_link(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    format!(
        "<td style=\"color: #e8e9f0\"><div style=\"margin: 0 8px\">|</div></td><td><a href=\"{}\">Unsubscribe</a></td>",
        htmlspecialchars(url),
    )
}

fn build_params(vars: &BTreeMap<String, String>, escape_html: bool) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    for (key, value) in vars {
        let placeholder = format!("{{{{{key}}}}}");
        let rendered = if escape_html { htmlspecialchars(value) } else { value.clone() };
        params.insert(placeholder, rendered);
    }
    params
}

fn add_rich_text_params(params: &mut BTreeMap<String, String>) {
    params.insert("{{b}}".to_owned(), "<strong>".to_owned());
    params.insert("{{/b}}".to_owned(), "</strong>".to_owned());
}

/// `Template::render($useContent)` for a string template.
fn render_string(content: &str, params: &BTreeMap<String, String>, use_content: bool) -> String {
    let base = if use_content { content.to_owned() } else { nl2p(content) };
    strtr(&base, params)
}

/// `Utopia\Http\View::FILTER_NL2P`.
fn nl2p(value: &str) -> String {
    let mut paragraphs = String::new();
    for line in value.split("\n\n") {
        // PHP `trim($line)` strips ASCII whitespace + NUL + vertical tab; bool truthiness also treats "0" as falsy.
        let trimmed = line.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\0' | '\x0B'));
        if !trimmed.is_empty() && trimmed != "0" {
            paragraphs.push_str("<p>");
            paragraphs.push_str(line);
            paragraphs.push_str("</p>");
        }
    }
    paragraphs.replace('\n', "<br />")
}

/// PHP `htmlspecialchars($value, ENT_QUOTES, 'UTF-8')`.
pub fn htmlspecialchars(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#039;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Single-pass replacement matching PHP's `strtr(string, array)`: longest matching key wins at each
/// byte offset, and substituted text is never re-scanned.
pub fn strtr(input: &str, pairs: &BTreeMap<String, String>) -> String {
    if pairs.is_empty() || input.is_empty() {
        return input.to_owned();
    }
    // Sort keys longest-first so overlapping placeholders resolve identically to PHP's strtr.
    let mut ordered: Vec<(&str, &str)> =
        pairs.iter().filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ordered.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        let mut matched = None;
        for &(key, val) in &ordered {
            if rest.starts_with(key) {
                matched = Some((key.len(), val));
                break;
            }
        }
        if let Some((len, val)) = matched {
            out.push_str(val);
            i += len;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Strip HTML/PHP tags (`<...>`) as PHP's `strip_tags()` does for rendered subjects and previews.
pub fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut in_quote: Option<char> = None;
            for next in chars.by_ref() {
                if let Some(q) = in_quote {
                    if next == q {
                        in_quote = None;
                    }
                } else if next == '"' || next == '\'' {
                    in_quote = Some(next);
                } else if next == '>' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_subject_heading_body_preview_and_unsubscribe_link() {
        let mut vars = BTreeMap::new();
        vars.insert("name".to_owned(), "Ada <Lovelace>".to_owned());
        vars.insert("unsubscribeUrl".to_owned(), "https://console.example/unsub?a=1&b=2".to_owned());

        let rendered = render_mail(&RenderInput {
            subject: "Hello {{name}}",
            body: "Hi {{b}}{{name}}{{/b}}",
            preview: "Welcome {{name}}",
            body_template: "email-base-styled.tpl",
            variables: &vars,
            host: "https://cloud.appwrite.io",
            year: "2026",
        })
        .unwrap();

        // strip_tags removes `<Lovelace>` in subject just like PHP's strip_tags() does!
        assert_eq!(rendered.subject, "Hello Ada ");
        assert!(rendered.body.contains("Hi <strong>Ada &lt;Lovelace&gt;</strong>"));
        assert!(rendered.body.contains("href=\"https://console.example/unsub?a=1&amp;b=2\">Unsubscribe</a>"));
        assert!(rendered.body.contains("&#x200C;&nbsp;"));
        assert!(!rendered.body.contains("{{unsubscribeLink}}"));
    }

    #[test]
    fn single_pass_strtr_does_not_reexpand_variable_values() {
        let mut vars = BTreeMap::new();
        vars.insert("name".to_owned(), "{{secret}}".to_owned());
        vars.insert("secret".to_owned(), "LEAKED".to_owned());

        let rendered = render_mail(&RenderInput {
            subject: "Hi {{name}}",
            body: "Body {{name}}",
            preview: "",
            body_template: "email-base.tpl",
            variables: &vars,
            host: "https://example.test",
            year: "2026",
        })
        .unwrap();

        assert_eq!(rendered.subject, "Hi {{secret}}");
        assert!(rendered.body.contains("Body {{secret}}"));
        assert!(!rendered.body.contains("LEAKED"));
    }
}
