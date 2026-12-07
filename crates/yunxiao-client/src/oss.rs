use std::time::Duration;

use http::StatusCode;
use reqwest::{Client, redirect::Policy};
use thiserror::Error;
use url::Url;

const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone)]
pub struct OssClient {
    http: Client,
}

#[derive(Debug)]
pub struct OssImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

#[derive(Debug, Error)]
pub enum OssError {
    #[error("invalid OSS image URL: {0}")]
    InvalidUrl(&'static str),
    #[error("OSS image request failed")]
    Request(#[source] reqwest::Error),
    #[error("OSS image request returned HTTP {0}")]
    Status(StatusCode),
    #[error("OSS image has unsupported content type {0}")]
    ContentType(String),
    #[error("OSS image uses unsupported content encoding")]
    ContentEncoding,
    #[error("OSS image exceeds the 5 MiB limit")]
    TooLarge,
    #[error("OSS image bytes do not match {0}")]
    InvalidBytes(String),
}

impl OssClient {
    pub fn new() -> Result<Self, reqwest::Error> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(Policy::none())
            .user_agent(concat!("yunxiao-mcp-server/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http })
    }

    pub async fn download_image(&self, url: &str) -> Result<OssImage, OssError> {
        let url = parse_oss_url(url)?;
        let response = self.http.get(url).send().await.map_err(OssError::Request)?;
        if response.status() != StatusCode::OK {
            return Err(OssError::Status(response.status()));
        }
        if response
            .headers()
            .get("content-encoding")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        {
            return Err(OssError::ContentEncoding);
        }
        if response.content_length().is_some_and(|length| length > MAX_IMAGE_BYTES as u64) {
            return Err(OssError::TooLarge);
        }

        let mime_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .filter(|value| {
                matches!(*value, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
            })
            .map(str::to_owned)
            .ok_or_else(|| {
                OssError::ContentType(
                    response
                        .headers()
                        .get("content-type")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("unknown")
                        .to_owned(),
                )
            })?;

        let mut response = response;
        let mut bytes = Vec::with_capacity(
            response.content_length().unwrap_or_default().min(MAX_IMAGE_BYTES as u64) as usize,
        );
        while let Some(chunk) = response.chunk().await.map_err(OssError::Request)? {
            if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
                return Err(OssError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        validate_magic(&bytes, &mime_type)?;
        Ok(OssImage { bytes, mime_type })
    }
}

fn parse_oss_url(value: &str) -> Result<Url, OssError> {
    let url = Url::parse(value).map_err(|_| OssError::InvalidUrl("invalid URL"))?;
    if url.scheme() != "https" {
        return Err(OssError::InvalidUrl("only HTTPS is allowed"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(OssError::InvalidUrl("userinfo is not allowed"));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(OssError::InvalidUrl("custom ports are not allowed"));
    }
    let host = url.host_str().ok_or(OssError::InvalidUrl("missing host"))?.to_ascii_lowercase();
    let is_aliyun = host == "aliyuncs.com" || host.ends_with(".aliyuncs.com");
    let is_oss = host.split('.').any(|label| label == "oss" || label.starts_with("oss-"));
    if !is_aliyun || !is_oss {
        return Err(OssError::InvalidUrl("host is not an Aliyun OSS host"));
    }
    Ok(url)
}

fn validate_magic(bytes: &[u8], mime_type: &str) -> Result<(), OssError> {
    let valid = match mime_type {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        _ => false,
    };
    if !valid {
        return Err(OssError::InvalidBytes(mime_type.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_oss_urls() {
        assert!(
            parse_oss_url("https://bucket.oss-cn-hangzhou.aliyuncs.com/image.png?Signature=x")
                .is_ok()
        );
        assert!(parse_oss_url("http://bucket.oss-cn-hangzhou.aliyuncs.com/image.png").is_err());
        assert!(parse_oss_url("https://example.com/image.png").is_err());
        assert!(parse_oss_url("https://127.0.0.1/image.png").is_err());
    }

    #[test]
    fn validates_png_magic() {
        assert!(validate_magic(b"\x89PNG\r\n\x1a\nrest", "image/png").is_ok());
        assert!(validate_magic(b"not-a-png", "image/png").is_err());
    }
}
