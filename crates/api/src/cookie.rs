//! La session d'un navigateur : un cookie que le JavaScript ne lit pas, et les contrôles qui
//! empêchent une autre page de s'en servir.

use crate::{error::ApiError, state::AppState};
use arcmail_control::SessionPort;
use axum::{
    extract::{ConnectInfo, MatchedPath},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
};
use std::net::SocketAddr;

/// Posé par nos interfaces. Une page d'une autre origine ne peut pas l'ajouter sans demander
/// d'abord la permission (CORS), qui ne la donne pas.
pub(crate) const CLIENT_HEADER: &str = "x-arcmail-client";

/// Les cookies ne distinguent pas les ports : un nom par port.
fn name(port: SessionPort) -> &'static str {
    match port {
        SessionPort::Admin => "arcmail_admin",
        SessionPort::Web => "arcmail_web",
    }
}

/// La session que porte le cookie de ce port. Un jeton d'API n'y a rien à faire.
pub(crate) fn read(headers: &HeaderMap, port: SessionPort) -> Option<&str> {
    let pairs = headers.get_all(header::COOKIE).iter();
    pairs
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name(port))
        .map(|(_, value)| value)
        .filter(|v| v.starts_with("arcs_") && v.len() <= 200)
}

pub(crate) fn from_web_client(headers: &HeaderMap) -> bool {
    headers
        .get(CLIENT_HEADER)
        .is_some_and(|v| v.as_bytes() == b"web")
}

/// La dernière valeur d'un en-tête `X-Forwarded-*`, celle qu'a écrite le relais le plus proche, et
/// seulement si ce relais est déclaré : sinon c'est l'appelant qui l'a choisie.
fn forwarded<'a>(app: &AppState, parts: &'a Parts, header: &str) -> Option<&'a str> {
    let ConnectInfo(peer) = parts.extensions.get::<ConnectInfo<SocketAddr>>()?;
    if !app.is_trusted_proxy(peer.ip().to_canonical()) {
        return None;
    }
    let value = parts.headers.get_all(header).iter().next_back()?;
    value.to_str().ok()?.rsplit(',').next().map(str::trim)
}

fn tls_by_relay(app: &AppState, parts: &Parts) -> bool {
    forwarded(app, parts, "x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// `origin` désigne-t-elle `host` ? Le port par défaut s'écrit ou non, d'un côté comme de l'autre.
fn same_origin(origin: &str, host: &str, tls: bool) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let default = match scheme {
        "https" => ":443",
        "http" if !tls => ":80",
        _ => return false,
    };
    let bare = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.strip_suffix(default).unwrap_or(&text).to_owned()
    };
    !authority.is_empty() && bare(authority) == bare(host)
}

/// L'unique valeur d'un en-tête.
fn only(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut all = headers.get_all(name).iter();
    let first = all.next()?;
    all.next().is_none().then(|| first.to_str().ok()).flatten()
}

fn origin(parts: &Parts) -> Option<&str> {
    only(&parts.headers, header::ORIGIN)
}

/// Ce qu'exige une requête qui ouvre ou emploie un cookie pour autre chose qu'une lecture.
pub(crate) fn check_csrf(app: &AppState, parts: &Parts) -> Result<(), ApiError> {
    let host = forwarded(app, parts, "x-forwarded-host").or_else(|| {
        only(&parts.headers, header::HOST).or_else(|| parts.uri.authority().map(|a| a.as_str()))
    });
    let same = origin(parts)
        .zip(host)
        .is_some_and(|(origin, host)| same_origin(origin, host, tls_by_relay(app, parts)));
    if same && from_web_client(&parts.headers) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "bad_origin",
            "requête refusée : origine ou en-tête de l'interface absents",
        ))
    }
}

const ATTACHMENT: &str = "/api/v1/tenants/{tenant}/messages/{message}/attachments/{ordinal}";

/// Un mail dont on affiche les images distantes peut nommer Arcmail : le navigateur y joindrait le
/// cookie, et le lecteur consulterait sans le vouloir. Seule une pièce s'affiche en image. Les
/// navigateurs ne le disent qu'en `https` (ou sur la machine même).
pub(crate) fn check_image(parts: &Parts) -> Result<(), ApiError> {
    let image = only(&parts.headers, HeaderName::from_static("sec-fetch-dest")) == Some("image");
    let path = parts.extensions.get::<MatchedPath>();
    if image && path.is_none_or(|p| p.as_str() != ATTACHMENT) {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

/// `Secure` derrière TLS. Une origine en `https://`, déjà vérifiée, le prouve aussi : un relais
/// oublié dans les réglages ne doit pas laisser le cookie partir en clair.
pub(crate) fn secure(app: &AppState, parts: &Parts) -> bool {
    tls_by_relay(app, parts) || origin(parts).is_some_and(|o| o.starts_with("https://"))
}

fn cookie(port: SessionPort, value: &str, extra: &str, secure: bool) -> Option<HeaderValue> {
    let secure = if secure { "; Secure" } else { "" };
    let name = name(port);
    let text = format!("{name}={value}; HttpOnly; SameSite=Strict; Path=/{extra}{secure}");
    let mut value = HeaderValue::from_str(&text).ok()?;
    value.set_sensitive(true);
    Some(value)
}

pub(crate) fn set(port: SessionPort, token: &str, secure: bool) -> Result<HeaderValue, ApiError> {
    cookie(port, token, "", secure).ok_or_else(|| ApiError::internal("cookie de session illisible"))
}

pub(crate) fn clear(port: SessionPort, secure: bool) -> Option<HeaderValue> {
    cookie(port, "", "; Max-Age=0", secure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_the_host_seen_by_the_client() {
        for (origin, host, tls) in [
            ("http://mail.example.ch", "mail.example.ch", false),
            ("https://Mail.Example.ch", "mail.example.ch:443", true),
            ("http://127.0.0.1:8484", "127.0.0.1:8484", false),
            ("https://mail.example.ch", "mail.example.ch", false),
            ("http://[::1]:8484", "[::1]:8484", false),
        ] {
            assert!(same_origin(origin, host, tls), "{origin} {host}");
        }
        for (origin, host, tls) in [
            ("null", "mail.example.ch", false),
            ("http://", "", false),
            ("http://autre.example.ch", "mail.example.ch", false),
            ("http://mail.example.ch.pirate.ch", "mail.example.ch", false),
            ("http://127.0.0.1:8485", "127.0.0.1:8484", false),
            ("http://mail.example.ch", "mail.example.ch", true),
            ("ftp://mail.example.ch", "mail.example.ch", false),
        ] {
            assert!(!same_origin(origin, host, tls), "{origin} {host}");
        }
    }

    #[test]
    fn each_port_reads_its_own_cookie() {
        let mut headers = HeaderMap::new();
        let text = "a=1; arcmail_web=arcs_w; arcmail_admin=arcs_a";
        headers.insert(header::COOKIE, HeaderValue::from_static(text));
        assert_eq!(read(&headers, SessionPort::Web), Some("arcs_w"));
        assert_eq!(read(&headers, SessionPort::Admin), Some("arcs_a"));
        let text = "arcmail_web=arc_jeton";
        headers.insert(header::COOKIE, HeaderValue::from_static(text));
        assert_eq!(read(&headers, SessionPort::Web), None);
    }
}
