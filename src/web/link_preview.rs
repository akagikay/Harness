//! Server-side page preview for links clicked inside a session.
//!
//! When the user clicks a URL in a message the page opens *inside the harness*,
//! in the inspector's browser pane, rather than in a second browser tab. That
//! means the harness itself has to fetch the page, which is exactly what
//! `web_fetch` refuses to do for loopback and private hosts: this is a second
//! fetcher, reachable by a click rather than by the model, so it inherits the
//! same host policy rather than inventing a weaker one.
//!
//! What comes back is text, never markup: the extraction is
//! `strip_html_tags`, and the UI escapes it again on render. A remote page
//! therefore cannot inject script, style or attributes into the app, whatever
//! it returns.

use serde::Serialize;

/// The redirect policy, written once here, mirrors `web_fetch`: a redirect is a
/// second request the user never named, so it is bounded and every hop is
/// re-validated against the same host rules.
const MAX_REDIRECTS: usize = 5;

/// A separate, smaller cap than `web_fetch`'s: this payload is rendered in a
/// pane as text, not fed to a model, and 4 MB of escaped text in a pane is
/// already unusable. The cap is enforced while streaming, so a hostile
/// `Content-Length` cannot buffer unbounded memory first.
const MAX_PREVIEW_BODY_BYTES: usize = 1024 * 1024;

/// How long a single preview fetch may take before the pane reports failure.
const PREVIEW_TIMEOUT_SECS: u64 = 15;

/// One preview, ready to render. The `text` field is plain text extracted from
/// the response body - never raw HTML.
#[derive(Debug, Serialize)]
pub struct LinkPreview {
    /// The URL that was asked for.
    pub url: String,
    /// The URL that actually answered (after redirects).
    pub final_url: String,
    /// `<title>`, when the body had one and it was not empty.
    pub title: String,
    /// The response's content type, when it declared one.
    pub content_type: String,
    /// True when the body hit [`MAX_PREVIEW_BODY_BYTES`] and was cut short.
    pub truncated: bool,
    /// The readable text of the page (or the raw text for a text body).
    pub text: String,
    /// A plain-language reason the page could not be read. Present exactly when
    /// there is nothing useful to show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Build a client that refuses internal hosts *and* internal redirect targets.
///
/// The policy closure runs for every hop, so a public URL that 302s to
/// `http://169.254.169.254/` is refused at the hop, exactly as the comment in
/// `web_fetch` describes it.
fn preview_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(PREVIEW_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            // Clone before deciding: `attempt.url()` borrows the attempt and
            // `attempt.error(...)` consumes it.
            let url = attempt.url().clone();
            let scheme = url.scheme().to_string();
            if scheme != "http" && scheme != "https" {
                return attempt.error(format!("redirect to unsupported scheme '{}:'", scheme));
            }
            if !crate::plugins::web_fetch::private_hosts_allowed() {
                if let Some(host) = url.host_str() {
                    if crate::plugins::web_fetch::host_is_internal(host) {
                        return attempt.error(format!(
                            "redirect to '{}' ({}), a loopback, link-local or private address",
                            url, host
                        ));
                    }
                }
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Pull a human-readable title out of an HTML body.
///
/// Only used for the pane's header line. A missing or empty title is fine: the
/// pane shows the URL instead, so there is no reason to invent one.
pub(crate) fn extract_title(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("<title") {
        let start = search_from + rel;
        // Reject `<titlerow>`, `<titles>` and friends: the char after "title"
        // must end the tag (`>` or whitespace), exactly as a parser would.
        let after = lower[start + "<title".len()..].chars().next();
        if !matches!(after, Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            search_from = start + "<title".len();
            continue;
        }
        let open = match lower[start..].find('>') {
            Some(i) => start + i + 1,
            None => return String::new(),
        };
        let close = match lower[open..].find("</title") {
            Some(i) => open + i,
            None => return String::new(),
        };
        let raw = html
            .get(open..close)
            .or_else(|| html.get(open..(open + (close - open).min(html.len() - open))))
            .unwrap_or("");
        return collapse_whitespace(raw);
    }
    String::new()
}

/// Collapse runs of whitespace so a title spread over several lines by a
/// pretty-printer still renders as one line, then trim.
fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fetch `url` server-side and return readable text for the preview pane.
///
/// Errors are *returned as data* (`LinkPreview.error`) rather than as an HTTP
/// failure, for every case the user can act on: an unsupported scheme, an
/// internal host, a dead host, a non-success status, an undecodable body. The
/// pane needs to say *why* nothing is shown, and a 400 with a JSON body would
/// leave it showing a spinner or a blank box instead.
pub async fn fetch_link_preview(url_str: &str) -> LinkPreview {
    let trimmed = url_str.trim();
    // Borrow-check-safe validation: `validate_fetch_url` owns the parse.
    let target = match crate::plugins::web_fetch::validate_fetch_url(trimmed) {
        Ok(u) => u,
        Err(e) => {
            return LinkPreview {
                url: trimmed.to_string(),
                final_url: String::new(),
                title: String::new(),
                content_type: String::new(),
                truncated: false,
                text: String::new(),
                error: Some(e),
            }
        }
    };

    let client = match preview_client() {
        Ok(c) => c,
        Err(e) => {
            return LinkPreview {
                url: trimmed.to_string(),
                final_url: target.to_string(),
                title: String::new(),
                content_type: String::new(),
                truncated: false,
                text: String::new(),
                error: Some(e),
            }
        }
    };

    let response = match client
        .get(target)
        .header("User-Agent", "DeepSeek-Harness-Agent/0.1.0")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return LinkPreview {
                url: trimmed.to_string(),
                final_url: String::new(),
                title: String::new(),
                content_type: String::new(),
                truncated: false,
                text: String::new(),
                error: Some(format!("Failed to fetch '{}': {}", trimmed, e)),
            }
        }
    };

    let final_url = response.url().to_string();
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if !status.is_success() {
        let error = Some(format!("HTTP {}: {}", status.as_u16(), final_url));
        return LinkPreview {
            url: trimmed.to_string(),
            final_url,
            title: String::new(),
            content_type,
            truncated: false,
            text: String::new(),
            error,
        };
    }

    let (body, truncated) =
        match crate::plugins::web_fetch::read_body_capped(response, MAX_PREVIEW_BODY_BYTES).await {
            Ok(v) => v,
            Err(e) => {
                return LinkPreview {
                    url: trimmed.to_string(),
                    final_url,
                    title: String::new(),
                    content_type,
                    truncated: false,
                    text: String::new(),
                    error: Some(e),
                }
            }
        };

    // Plain-text bodies render as-is; anything else goes through the stripper,
    // which is a no-op for text that has no tags in it.
    let text = if content_type.starts_with("text/plain")
        || content_type == "application/json"
        || content_type.contains("javascript")
    {
        body.clone()
    } else {
        crate::plugins::web_fetch::strip_html_tags(&body)
    };
    let title = if content_type.starts_with("text/html") || content_type.is_empty() {
        extract_title(&body)
    } else {
        String::new()
    };

    LinkPreview {
        url: trimmed.to_string(),
        final_url,
        title,
        content_type,
        truncated,
        text,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_read_from_a_real_shape() {
        assert_eq!(
            extract_title("<!doctype html><html><head><title>  Example   Domain\n</title></head>"),
            "Example Domain"
        );
    }

    #[test]
    fn missing_or_partial_titles_read_as_empty_not_panics() {
        assert_eq!(extract_title("<html><head></head><body>no title</body>"), "");
        assert_eq!(extract_title("<title>"), "");
        assert_eq!(extract_title("<title>unclosed"), "");
        assert_eq!(extract_title("<titlerow>not a title</titlerow><title>real</title>"), "real");
    }

    #[test]
    fn internal_and_non_http_targets_are_refused_before_any_request() {
        // Same policy as web_fetch: the previewer is a second door onto the
        // same SSRF surface, so it must not be the weaker one.
        for bad in [
            "http://127.0.0.1:8399/api/config",
            "http://localhost:11434/v1/models",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.1.2.3/",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            let preview = block_on(fetch_link_preview(bad));
            assert!(
                preview.error.is_some(),
                "'{}' must be refused with a reason, got text {:?}",
                bad,
                preview.text
            );
            assert!(preview.text.is_empty());
            assert!(
                preview.error.as_deref().unwrap_or("").contains("Refusing")
                    || preview.error.as_deref().unwrap_or("").contains("Invalid URL"),
                "'{}' must say why: {:?}",
                bad,
                preview.error
            );
        }
    }

    /// Drive the future to completion in a runtime shared by the test module.
    fn block_on(fut: impl std::future::Future<Output = LinkPreview>) -> LinkPreview {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }
}