//! Helpers for Mumble's text messages, which are HTML fragments.

/// Converts a message to plain text: line-break tags become newlines, other
/// tags are dropped, and common entities are decoded. Meant for notifications
/// and terminals; the app UI should render the HTML (sanitised) instead.
pub fn html_to_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                let mut tag = String::new();
                for t in chars.by_ref() {
                    if t == '>' {
                        break;
                    }
                    tag.push(t);
                }
                let name: String = tag
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if matches!(name.as_str(), "br" | "p" | "div" | "li" | "tr") && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            '&' => {
                let mut entity = String::new();
                while let Some(&e) = chars.peek() {
                    if e == ';' || entity.len() > 8 {
                        break;
                    }
                    entity.push(e);
                    chars.next();
                }
                let decoded = match entity.as_str() {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" => Some(' '),
                    e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
                    e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
                    _ => None,
                };
                match (decoded, chars.peek()) {
                    (Some(d), Some(';')) => {
                        chars.next();
                        out.push(d);
                    }
                    _ => {
                        out.push('&');
                        out.push_str(&entity);
                    }
                }
            }
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// Escapes plain text for sending as a Mumble message.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_and_entities() {
        assert_eq!(
            html_to_plain("<b>Welcome</b> to <a href=\"x\">our</a> server!<br/>Rules &amp; info &#x263A; &#65;"),
            "Welcome to our server!\nRules & info \u{263A} A"
        );
        assert_eq!(html_to_plain("AT&T &bogus; 1 < 2"), "AT&T &bogus; 1");
        assert_eq!(html_to_plain("<p>one</p><p>two</p>"), "one\ntwo");
    }

    #[test]
    fn escapes() {
        assert_eq!(escape_html("a<b & \"c\"\nd"), "a&lt;b &amp; &quot;c&quot;<br>d");
        assert_eq!(html_to_plain(&escape_html("x < y & z")), "x < y & z");
    }
}
