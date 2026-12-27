use std::time::Duration;

use anyhow::{Context as _, bail};
use rusty_s3::{Bucket, Credentials, S3Action as _, UrlStyle};
use ureq::Agent;

use super::setting;
use crate::config::Config;

const SIGNATURE_LIFETIME: Duration = Duration::from_mins(5);
const MAX_ENTRY_SIZE: u64 = 2_000_000_000;

/// Entries in an S3-compatible bucket.
pub struct S3 {
    bucket: Bucket,
    credentials: Credentials,
    prefix: String,
    writable: bool,
    agent: Agent,
}

impl S3 {
    pub fn new(config: &Config) -> anyhow::Result<Option<Self>> {
        let s3 = &config.s3;
        let Some(name) = setting("CACHEW_S3_BUCKET", s3.bucket.as_ref()) else {
            return Ok(None);
        };
        let from_env =
            setting("AWS_ACCESS_KEY_ID", None).zip(setting("AWS_SECRET_ACCESS_KEY", None));
        let credentials = if let Some((id, secret)) = from_env {
            (id, secret, setting("AWS_SESSION_TOKEN", None))
        } else if let Some(keys) = &config.s3_keys {
            let (id, secret) = (&keys.access_key_id, &keys.secret_access_key);
            (id.clone(), secret.clone(), keys.session_token.clone())
        } else {
            // The bucket is a shared setting, but not everybody has access to it.
            eprintln!("cachew: no keys for the S3 bucket, using only the local cache");
            return Ok(None);
        };
        let credentials = match credentials {
            (id, secret, Some(token)) => Credentials::new_with_token(id, secret, token),
            (id, secret, None) => Credentials::new(id, secret),
        };
        let region = setting("CACHEW_S3_REGION", s3.region.as_ref())
            .or_else(|| setting("AWS_REGION", None))
            .unwrap_or_else(|| "us-east-1".to_owned());
        let endpoint = setting("CACHEW_S3_ENDPOINT", s3.endpoint.as_ref())
            .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
        let endpoint = endpoint.parse().context("invalid S3 endpoint")?;
        let bucket = Bucket::new(endpoint, UrlStyle::Path, name, region)
            .context("invalid S3 bucket settings")?;
        let agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_mins(2)))
            .http_status_as_error(false)
            .build()
            .into();
        Ok(Some(Self {
            bucket,
            credentials,
            prefix: setting("CACHEW_S3_PREFIX", s3.prefix.as_ref())
                .unwrap_or_else(|| "cachew".to_owned()),
            // Whoever can write can fake a passing test, so writing is an explicit choice.
            writable: setting("CACHEW_S3_WRITE", None).map_or_else(
                || s3.write.unwrap_or(false),
                |value| value == "1" || value == "true",
            ),
            agent,
        }))
    }

    fn object(&self, key: &str) -> String {
        format!("{}/{key}.tar.zst", self.prefix.trim_matches('/'))
    }

    pub fn get(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let object = self.object(key);
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &object)
            .sign(SIGNATURE_LIFETIME);
        let mut response = self.agent.get(url.as_str()).call()?;
        match response.status().as_u16() {
            200 => Ok(Some(
                response
                    .body_mut()
                    .with_config()
                    .limit(MAX_ENTRY_SIZE)
                    .read_to_vec()?,
            )),
            404 => Ok(None),
            status => bail!("GET {object} returned status {status}"),
        }
    }

    pub fn put(&self, key: &str, bytes: &[u8]) -> anyhow::Result<()> {
        if !self.writable {
            return Ok(());
        }
        let object = self.object(key);
        let url = self
            .bucket
            .put_object(Some(&self.credentials), &object)
            .sign(SIGNATURE_LIFETIME);
        let response = self.agent.put(url.as_str()).send(bytes)?;
        if !response.status().is_success() {
            bail!(
                "PUT {object} returned status {}",
                response.status().as_u16()
            );
        }
        Ok(())
    }
}
