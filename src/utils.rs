use axum::http::HeaderValue;

pub fn is_term(user_agent: Option<&HeaderValue>) -> bool {
    let user_agent = match user_agent {
        Some(ua) => match ua.to_str() {
            Ok(s) => s,
            Err(_) => {
                tracing::debug!("invalid user agent header");
                return false;
            }
        },
        None => {
            tracing::debug!("no user agent provided");
            return false;
        }
    };

    let lowered = user_agent.to_ascii_lowercase();

    if lowered.contains("curl") || lowered.starts_with("wget") {
        return true;
    }

    tracing::debug!("user agent: {}", user_agent);

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(ua: &str) -> bool {
        is_term(Some(&HeaderValue::from_str(ua).unwrap()))
    }

    #[test]
    fn detects_terminal_clients() {
        assert!(check("curl/8.5.0"));
        assert!(check("Wget/1.21.4"));
        assert!(check("wget2/2.1.0"));
    }

    #[test]
    fn rejects_browsers_and_missing_ua() {
        assert!(!check("Mozilla/5.0 (X11; Linux x86_64; rv:137.0) Gecko/20100101 Firefox/137.0"));
        assert!(!is_term(None));
    }
}
