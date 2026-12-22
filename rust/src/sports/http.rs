use super::{Fetch, Params, Reply};
use crate::lyrics::USER_AGENT;
use anyhow::{Context, bail, ensure};
use flate2::read::GzDecoder;
use futures_util::{
    StreamExt,
    future::{BoxFuture, FutureExt},
};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING};
use serde_json::Value;
use std::io::Read;
use std::time::Duration;

const MAX_REPLY: usize = 2 * 1024 * 1024;

pub struct GzipFetch {
    client: reqwest::Client,
}

impl GzipFetch {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(timeout)
            .build()?;
        Ok(Self { client })
    }
}

impl Fetch for GzipFetch {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let request = self
            .client
            .get(url)
            .query(&params)
            .header(ACCEPT_ENCODING, "gzip");
        async move {
            let response = request.send().await?;
            let status = response.status().as_u16();
            if status != 200 {
                return Ok((status, Value::Null));
            }
            let encoding = response.headers().get(CONTENT_ENCODING).cloned();
            let mut body = Vec::new();
            let mut chunks = response.bytes_stream();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk?;
                ensure!(
                    body.len() + chunk.len() <= MAX_REPLY,
                    "the reply is too large"
                );
                body.extend_from_slice(&chunk);
            }
            let body = match encoding.as_ref().map(|e| e.as_bytes()) {
                None | Some(b"identity") => body,
                Some(b"gzip") => unzip(&body)?,
                Some(_) => bail!("the reply has an unknown encoding"),
            };
            Ok((status, serde_json::from_slice(&body)?))
        }
        .boxed()
    }
}

fn unzip(body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut plain = Vec::new();
    GzDecoder::new(body)
        .take(MAX_REPLY as u64 + 1)
        .read_to_end(&mut plain)
        .context("the reply is not valid gzip")?;
    ensure!(plain.len() <= MAX_REPLY, "the reply is too large");
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::Request, http::StatusCode};
    use flate2::{Compression, write::GzEncoder};
    use serde_json::json;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    fn zip(plain: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(plain).unwrap();
        encoder.finish().unwrap()
    }

    async fn ask(
        status: u16,
        encoding: Option<&'static str>,
        body: Vec<u8>,
    ) -> (anyhow::Result<Reply>, String) {
        let seen = Arc::new(Mutex::new(String::new()));
        let noted = seen.clone();
        let app = Router::new().fallback(move |request: Request| {
            *noted.lock().unwrap() = format!("{} {:?}", request.uri(), request.headers());
            let mut reply = axum::http::Response::new(axum::body::Body::from(body.clone()));
            *reply.status_mut() = StatusCode::from_u16(status).unwrap();
            if let Some(encoding) = encoding {
                let encoding = encoding.parse().unwrap();
                reply.headers_mut().insert(CONTENT_ENCODING, encoding);
            }
            async move { reply }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/scoreboard", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let fetch = GzipFetch::new(Duration::from_secs(8)).unwrap();
        let reply = fetch.fetch(url, vec![("dates", "20261221".into())]).await;
        server.abort();
        let seen = seen.lock().unwrap().clone();
        (reply, seen)
    }

    #[tokio::test]
    async fn asks_for_gzip_and_decodes_it() {
        let (reply, seen) = ask(200, Some("gzip"), zip(b"{\"events\":[]}")).await;
        assert_eq!(reply.unwrap(), (200, json!({"events": []})));
        assert!(seen.starts_with("/scoreboard?dates=20261221 "), "{seen}");
        assert!(seen.contains("\"accept-encoding\": \"gzip\""), "{seen}");
        assert!(seen.contains("\"user-agent\": \"tuxthing\""), "{seen}");
    }

    #[tokio::test]
    async fn plain_replies_and_failures_still_work() {
        let (reply, _) = ask(200, None, b"{\"events\":[]}".to_vec()).await;
        assert_eq!(reply.unwrap(), (200, json!({"events": []})));
        let (reply, _) = ask(503, Some("gzip"), Vec::new()).await;
        assert_eq!(reply.unwrap(), (503, Value::Null));
    }

    #[tokio::test]
    async fn broken_unknown_and_oversized_replies_are_errors() {
        let bomb = zip(&vec![b' '; MAX_REPLY + 1]);
        assert!(bomb.len() < MAX_REPLY / 10);
        for (encoding, body, message) in [
            ("gzip", bomb, "too large"),
            ("gzip", b"{\"events\":[]}".to_vec(), "not valid gzip"),
            ("br", Vec::new(), "unknown encoding"),
        ] {
            let (reply, _) = ask(200, Some(encoding), body).await;
            let error = reply.unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
    }
}
