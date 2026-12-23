//! Appels à l'API.

use crate::error::{CliError, Result, UNREACHABLE};
use serde_json::Value;
use std::{fs::File, io::Read, sync::Arc, time::Duration};
use ureq::{
    Agent, AsSendBody, Body,
    http::{Request, Response},
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// Une réponse JSON tient largement là-dedans.
const MAX_JSON: u64 = 64 << 20;

pub struct Client {
    agent: Agent,
    base: String,
    token: Option<String>,
}

/// Encode un segment ou une valeur de paramètre.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `?a=1&b=2` à partir des valeurs présentes.
pub fn query(pairs: &[(&str, Option<String>)]) -> String {
    let list: Vec<String> = pairs
        .iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", encode(value.as_deref()?))))
        .collect();
    if list.is_empty() {
        String::new()
    } else {
        format!("?{}", list.join("&"))
    }
}

impl Client {
    pub fn new(url: &str, token: Option<String>) -> Result<Self> {
        let base = url.trim_end_matches('/').to_owned();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(CliError::usage("adresse attendue en http:// ou https://"));
        }
        // `ring` comme dans tout le projet ; sa dépréciation vise l'absence d'algorithmes
        // post-quantiques, à traiter pour toutes les crates à la fois.
        #[allow(deprecated)]
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            // Un jeton ne suit pas une redirection.
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .tls_config(tls)
            .build()
            .new_agent();
        Ok(Self { agent, base, token })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: impl AsSendBody,
    ) -> Result<Response<Body>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base));
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        let request = request.body(body).map_err(CliError::failure)?;
        let response = self.agent.run(request).map_err(|e| {
            let message = format!("serveur {} injoignable : {e}", self.base);
            CliError::new(UNREACHABLE, "unreachable", message)
        })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let body = read_json(response).unwrap_or(Value::Null);
        let error = &body["error"];
        let code = error["code"].as_str().unwrap_or("http");
        let default = format!("réponse {status}");
        let message = error["message"].as_str().unwrap_or(&default);
        let mut refused = CliError::from_api(status, code, message);
        refused.details = error["details"].clone();
        Err(refused)
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let path = format!("/api/v1{path}");
        let response = match body {
            Some(body) => {
                let bytes = serde_json::to_vec(body).map_err(CliError::failure)?;
                self.send(method, &path, Some("application/json"), bytes)?
            }
            None => self.send(method, &path, None, ())?,
        };
        read_json(response)
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.call("GET", path, None)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.call("POST", path, Some(body))
    }

    pub fn post_empty(&self, path: &str) -> Result<Value> {
        self.call("POST", path, None)
    }

    pub fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.call("PUT", path, Some(body))
    }

    pub fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.call("PATCH", path, Some(body))
    }

    pub fn delete(&self, path: &str) -> Result<Value> {
        self.call("DELETE", path, None)
    }

    /// Envoie un fichier en flux.
    pub fn upload(&self, path: &str, file: File) -> Result<Value> {
        let path = format!("/api/v1{path}");
        let response = self.send("POST", &path, Some("application/octet-stream"), file)?;
        read_json(response)
    }

    /// Rend les en-têtes utiles et le corps en flux.
    pub fn download(&self, path: &str, body: Option<&Value>) -> Result<Download> {
        let path = format!("/api/v1{path}");
        let response = match body {
            Some(body) => {
                let bytes = serde_json::to_vec(body).map_err(CliError::failure)?;
                self.send("POST", &path, Some("application/json"), bytes)?
            }
            None => self.send("GET", &path, None, ())?,
        };
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let failures = header("x-arcmail-export-failures").and_then(|v| v.parse().ok());
        let disposition = header("content-disposition");
        let reader = response
            .into_body()
            .into_with_config()
            .limit(u64::MAX)
            .reader();
        Ok(Download {
            failures: failures.unwrap_or(0),
            disposition,
            reader: Box::new(reader),
        })
    }
}

pub struct Download {
    pub failures: u64,
    pub disposition: Option<String>,
    pub reader: Box<dyn Read>,
}

fn read_json(response: Response<Body>) -> Result<Value> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_with_config()
        .limit(MAX_JSON)
        .reader()
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| CliError::failure("réponse illisible du serveur"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_encoded() {
        let q = query(&[("a", Some("x y&z=é".into())), ("b", None)]);
        assert_eq!(q, "?a=x%20y%26z%3D%C3%A9");
    }
}
