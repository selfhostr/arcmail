//! Ce que chaque port sert. Le port de consultation, qu'on peut ouvrir aux utilisateurs, ne sert
//! que la liste ci-dessous : une route ajoutée sans y être inscrite n'y existe pas.

use crate::error::ApiError;
use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

const CONSULTATION: &[(Method, &str)] = &[
    (Method::GET, "/healthz"),
    (Method::GET, "/readyz"),
    (Method::POST, "/api/v1/auth/login"),
    (Method::POST, "/api/v1/auth/logout"),
    (Method::GET, "/api/v1/auth/me"),
    (Method::PUT, "/api/v1/auth/password"),
    (Method::GET, "/api/v1/auth/second-factor"),
    (Method::POST, "/api/v1/auth/second-factor/verify"),
    (Method::POST, "/api/v1/auth/second-factor/setup"),
    (Method::POST, "/api/v1/auth/second-factor/setup/confirm"),
    (Method::POST, "/api/v1/auth/second-factor/enroll"),
    (Method::POST, "/api/v1/auth/second-factor/activate"),
    (Method::POST, "/api/v1/auth/second-factor/disable"),
    (Method::POST, "/api/v1/auth/second-factor/recovery-codes"),
    (Method::GET, "/api/v1/tenants"),
    (Method::GET, "/api/v1/tenants/{tenant}"),
    (Method::GET, "/api/v1/tenants/{tenant}/accounts"),
    (Method::GET, "/api/v1/tenants/{tenant}/accounts/{account}"),
    (Method::GET, "/api/v1/tenants/{tenant}/archives"),
    (Method::GET, "/api/v1/tenants/{tenant}/archives/{archive}"),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/archives/{archive}/folders",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/archives/{archive}/messages",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/archives/{archive}/stats",
    ),
    (Method::GET, "/api/v1/tenants/{tenant}/messages"),
    (Method::GET, "/api/v1/tenants/{tenant}/messages/{message}"),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/messages/{message}/attachments/{ordinal}",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/messages/{message}/attachments.zip",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/messages/{message}/headers",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/messages/{message}/raw",
    ),
    (
        Method::GET,
        "/api/v1/tenants/{tenant}/messages/{message}/text",
    ),
    (Method::GET, RENDER),
    (Method::POST, "/api/v1/tenants/{tenant}/search"),
    (Method::POST, "/api/v1/tenants/{tenant}/export"),
    (Method::GET, "/api/v1/tenants/{tenant}/export/{ticket}"),
];

/// La page d'un mail, affichée dans un cadre par l'interface.
const RENDER: &str = "/api/v1/tenants/{tenant}/messages/{message}/render";

fn listed(method: &Method, path: &str) -> bool {
    // axum répond à HEAD par la route GET.
    let method = if *method == Method::HEAD {
        &Method::GET
    } else {
        method
    };
    CONSULTATION.iter().any(|(m, p)| m == method && *p == path)
}

/// Posé sur les routes du port de consultation, avant toute lecture de jeton ou de corps.
pub(crate) async fn guard(request: Request, next: Next) -> Response {
    let path = request.extensions().get::<MatchedPath>();
    if path.is_some_and(|p| listed(request.method(), p.as_str())) {
        return next.run(request).await;
    }
    // Un code à part : la ligne de commande envoyée ici doit pouvoir dire pourquoi.
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_served",
        "absent du port de consultation : utiliser le port d'administration (8485 par défaut, --url)",
    )
    .into_response()
}

/// Qui peut encadrer une réponse de l'API : personne, sauf la page d'un mail, par sa seule origine.
/// Une route qui le dit déjà dans sa CSP (pièce affichée) est laissée telle quelle ; sinon la
/// directive s'ajoute à part, les politiques se cumulant.
pub(crate) fn frame_ancestors(headers: &mut HeaderMap, matched: Option<&str>) {
    let decided = headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .any(|v| v.to_str().is_ok_and(|v| v.contains("frame-ancestors")));
    if !decided {
        let value = if matched == Some(RENDER) {
            "frame-ancestors 'self'"
        } else {
            "frame-ancestors 'none'"
        };
        headers.append(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(value),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policies(own: Option<&'static str>, matched: Option<&str>) -> Vec<String> {
        let mut headers = HeaderMap::new();
        if let Some(own) = own {
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(own),
            );
        }
        frame_ancestors(&mut headers, matched);
        let all = headers.get_all(header::CONTENT_SECURITY_POLICY).iter();
        all.map(|v| v.to_str().unwrap_or("").to_owned()).collect()
    }

    #[test]
    fn only_the_rendered_mail_can_be_framed_by_default() {
        let page = "sandbox; script-src 'none'";
        let framed = policies(Some(page), Some(RENDER));
        assert_eq!(framed, [page, "frame-ancestors 'self'"]);
        let raw = "/api/v1/tenants/{tenant}/messages/{message}/raw";
        for other in [None, Some(raw), Some("/healthz")] {
            assert_eq!(policies(None, other), ["frame-ancestors 'none'"]);
        }
        let shown = "sandbox; frame-ancestors 'self'";
        assert_eq!(policies(Some(shown), Some(raw)), [shown]);
    }

    #[test]
    fn head_follows_get_and_nothing_else_does() {
        assert!(listed(&Method::HEAD, "/api/v1/tenants"));
        assert!(!listed(&Method::POST, "/api/v1/tenants"));
        assert!(!listed(&Method::HEAD, "/api/v1/settings"));
    }
}
