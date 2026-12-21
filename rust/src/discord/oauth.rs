use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::BoxFuture;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, time::Duration};

pub const TOKEN_URL: &str = "https://discord.com/api/v10/oauth2/token";
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_LIFETIME: f64 = 604_800.0;

pub fn user_agent(version: &str) -> String {
    format!("DiscordBot (https://github.com/HenryVX7/TuxThing, {version})")
}

pub fn random_bytes(out: &mut [u8]) {
    if SystemRandom::new().fill(out).is_err() {
        panic!("the system random number generator failed");
    }
}

pub fn pkce_pair() -> (String, String) {
    let mut bytes = [0u8; 64];
    random_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest.as_ref());
    (verifier, challenge)
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default()
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: f64,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl Token {
    pub fn from_response(body: &Value, old_refresh: Option<&str>) -> Option<Token> {
        let access_token = body.get("access_token")?.as_str()?.to_owned();
        let expires_in = match body.get("expires_in") {
            Some(Value::Number(n)) => n.as_f64().filter(|v| *v != 0.0),
            Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|v| *v != 0.0),
            _ => None,
        }
        .unwrap_or(DEFAULT_LIFETIME);
        let refresh_token = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| old_refresh.map(str::to_owned));
        Some(Token {
            access_token,
            refresh_token,
            expires_at: now() + expires_in,
        })
    }

    pub fn parse(data: &[u8]) -> Option<Token> {
        let value: Value = serde_json::from_slice(data).ok()?;
        let access_token = value.get("access_token")?.as_str()?;
        if access_token.is_empty() {
            return None;
        }
        Some(Token {
            access_token: access_token.to_owned(),
            refresh_token: value
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_owned),
            expires_at: value
                .get("expires_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        })
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

pub type Form = Vec<(&'static str, String)>;

pub trait TokenEndpoint: Send + Sync {
    fn post(&self, form: Form) -> BoxFuture<'_, Result<(u16, Value), &'static str>>;
}

pub struct HttpEndpoint {
    url: String,
    user_agent: String,
    client: reqwest::Client,
}

impl HttpEndpoint {
    pub fn new(url: impl Into<String>, user_agent: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            url: url.into(),
            user_agent: user_agent.into(),
            client,
        }
    }
}

impl TokenEndpoint for HttpEndpoint {
    fn post(&self, form: Form) -> BoxFuture<'_, Result<(u16, Value), &'static str>> {
        Box::pin(async move {
            let response = self
                .client
                .post(&self.url)
                .header(reqwest::header::USER_AGENT, &self.user_agent)
                .form(&form)
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        "timeout"
                    } else {
                        "request failed"
                    }
                })?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(|_| "read failed")?;
            Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let (verifier, challenge) = pkce_pair();
        assert!((43..=128).contains(&verifier.len()));
        assert!(
            verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        assert_eq!(challenge, URL_SAFE_NO_PAD.encode(digest.as_ref()));
        assert_ne!(pkce_pair().0, verifier);
    }

    #[test]
    fn token_responses_keep_the_old_refresh_token() {
        let t = Token::from_response(&json!({"access_token": "a", "expires_in": 10}), Some("r"))
            .unwrap();
        assert_eq!(t.refresh_token.as_deref(), Some("r"));
        assert!(t.expires_at > now() + 5.0 && t.expires_at < now() + 15.0);
        let t = Token::from_response(&json!({"access_token": "a"}), None).unwrap();
        assert!(t.expires_at > now() + 600_000.0);
        assert!(Token::from_response(&json!({"error": "x"}), None).is_none());
        assert!(Token::from_response(&Value::Null, None).is_none());
    }

    #[test]
    fn stored_tokens_read_the_python_format() {
        let t =
            Token::parse(br#"{"access_token": "a", "refresh_token": null, "expires_at": 17.5}"#)
                .unwrap();
        assert_eq!((t.refresh_token, t.expires_at), (None, 17.5));
        assert!(Token::parse(b"[]").is_none());
        assert!(Token::parse(br#"{"access_token": ""}"#).is_none());
        assert!(!format!("{:?}", Token::parse(br#"{"access_token":"secret"}"#)).contains("secret"));
    }

    #[test]
    fn user_agent_names_the_project() {
        assert_eq!(
            user_agent("9.9"),
            "DiscordBot (https://github.com/HenryVX7/TuxThing, 9.9)"
        );
    }
}
