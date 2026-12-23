//! Codes à six chiffres (TOTP, RFC 6238 sur HOTP, RFC 4226) et codes de secours.
//!
//! SHA-1, six chiffres, pas de 30 s : ce que toutes les applications d'authentification lisent.

use crate::Result;
use crate::crypto::{self, Secret};
use arcmail_core::Timestamp;
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use zeroize::Zeroizing;

pub(crate) const STEP: i64 = 30;
/// Longueur d'un secret : celle de l'empreinte SHA-1 (RFC 4226, 4).
const SECRET_LEN: usize = 20;
/// Au-delà, le dernier pas accepté vient d'une horloge qui avançait : le garder bloquerait tous
/// les codes jusqu'à cette date.
const CLOCK_JUMP: i64 = 120;
pub(crate) const RECOVERY_CODES: usize = 10;
/// 16 caractères de base32 : 80 bits, assez pour une empreinte rapide.
const RECOVERY_BYTES: usize = 10;

pub(crate) fn new_secret() -> Result<Zeroizing<Vec<u8>>> {
    let mut secret = Zeroizing::new(vec![0u8; SECRET_LEN]);
    crypto::fill(&mut secret)?;
    Ok(secret)
}

/// La forme à recopier à la main.
pub(crate) fn base32(secret: &[u8]) -> Secret {
    Secret::new(BASE32_NOPAD.encode(secret))
}

/// L'adresse `otpauth://` que porte le code QR.
pub(crate) fn uri(secret: &[u8], login: &str) -> Secret {
    let mut label = String::new();
    for byte in login.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~@".contains(&byte) {
            label.push(char::from(byte));
        } else {
            label.push_str(&format!("%{byte:02X}"));
        }
    }
    let secret = base32(secret);
    Secret::new(format!(
        "otpauth://totp/Arcmail:{label}?secret={}&issuer=Arcmail",
        secret.expose()
    ))
}

/// Le code du compteur donné (RFC 4226, 5.3).
fn hotp(secret: &[u8], counter: u64, digits: u32) -> Option<String> {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).ok()?;
    mac.update(&counter.to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = usize::from(tag.last()? & 0x0f);
    let chunk: [u8; 4] = tag.get(offset..offset + 4)?.try_into().ok()?;
    let value = u32::from_be_bytes(chunk) & 0x7fff_ffff;
    let width = usize::try_from(digits).ok()?;
    Some(format!("{:0width$}", value % 10u32.checked_pow(digits)?))
}

/// Le code qu'afficherait l'application à cet instant, à partir de la clé à recopier.
#[cfg(test)]
pub(crate) fn code_at(base32: &str, time: Timestamp) -> String {
    let secret = BASE32_NOPAD.decode(base32.as_bytes()).unwrap_or_default();
    let counter = u64::try_from(time / STEP).unwrap_or(0);
    hotp(&secret, counter, 6).unwrap_or_default()
}

/// Ce qui ressemble à un code de l'application : six chiffres, les espaces d'un collage ôtés.
pub(crate) fn digits(code: &str) -> Option<String> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    (code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())).then_some(code)
}

/// Le pas de temps dont `code` est le code, à un pas près de `now`, et postérieur à `last` (le
/// dernier accepté : un code ne sert qu'une fois). Les trois pas sont toujours calculés et
/// comparés en temps constant.
pub(crate) fn matching_step(secret: &[u8], code: &str, now: Timestamp, last: i64) -> Option<i64> {
    let current = now.div_euclid(STEP);
    let last = if last > current.saturating_add(CLOCK_JUMP) {
        0
    } else {
        last
    };
    // `blake3::Hash` se compare en temps constant.
    let given = blake3::hash(code.as_bytes());
    let mut found = None;
    for step in [current - 1, current, current + 1] {
        let expected = u64::try_from(step).ok().and_then(|c| hotp(secret, c, 6));
        let same = expected.is_some_and(|e| blake3::hash(e.as_bytes()) == given);
        if same && step > last {
            found = Some(step);
        }
    }
    found
}

/// Un code de secours neuf, en quatre groupes de quatre.
pub(crate) fn new_recovery_code() -> Result<Secret> {
    let mut bytes = Zeroizing::new([0u8; RECOVERY_BYTES]);
    crypto::fill(&mut bytes[..])?;
    let text = Zeroizing::new(BASE32_NOPAD.encode(&bytes[..]));
    let groups: Vec<&str> = text
        .as_bytes()
        .chunks(4)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    Ok(Secret::new(groups.join("-")))
}

/// L'empreinte gardée d'un code de secours, quelle que soit sa mise en forme à la saisie.
pub(crate) fn recovery_hash(code: &str) -> Option<[u8; 32]> {
    let plain = Zeroizing::new(
        code.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect::<String>(),
    );
    (plain.len() == 16).then(|| *blake3::hash(plain.as_bytes()).as_bytes())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const RFC: &[u8] = b"12345678901234567890";

    /// RFC 6238, annexe B (SHA-1, huit chiffres).
    #[test]
    fn matches_the_vectors_of_rfc_6238() {
        for (time, code) in [
            (59, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000i64, "65353130"),
        ] {
            let counter = u64::try_from(time / STEP).unwrap();
            assert_eq!(hotp(RFC, counter, 8).unwrap(), code, "{time}");
        }
    }

    #[test]
    fn one_step_of_drift_and_no_replay() {
        let now = 1_800_000_015;
        let current = now / STEP;
        let code = |step: i64| hotp(RFC, u64::try_from(step).unwrap(), 6).unwrap();
        for drift in [-1, 0, 1] {
            let found = matching_step(RFC, &code(current + drift), now, 0);
            assert_eq!(found, Some(current + drift), "{drift}");
        }
        for drift in [-3, -2, 2, 3] {
            assert_eq!(matching_step(RFC, &code(current + drift), now, 0), None);
        }
        assert_eq!(matching_step(RFC, &code(current), now, current), None);
        assert_eq!(matching_step(RFC, &code(current - 1), now, current), None);
        let next = matching_step(RFC, &code(current + 1), now, current);
        assert_eq!(next, Some(current + 1));
        // Une horloge revenue d'une date lointaine ne bloque pas.
        let stale = matching_step(RFC, &code(current), now, current + 10_000);
        assert_eq!(stale, Some(current));
    }

    #[test]
    fn codes_are_read_as_typed_or_pasted() {
        assert_eq!(digits(" 123 456\n").as_deref(), Some("123456"));
        for bad in ["12345", "1234567", "12345a", "", "１２３４５６"] {
            assert_eq!(digits(bad), None, "{bad}");
        }
        let code = new_recovery_code().unwrap();
        assert_eq!(code.expose().len(), 19);
        let typed = code.expose().to_lowercase().replace('-', " ");
        assert_eq!(recovery_hash(code.expose()), recovery_hash(&typed));
        assert!(recovery_hash("123456").is_none());
    }
}
