//! UTF-7 modifié des noms de boîtes (RFC 3501, 5.1.3).

use base64::{
    Engine,
    alphabet::Alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

const ALPHABET: Alphabet =
    match Alphabet::new("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,") {
        Ok(a) => a,
        Err(_) => panic!("alphabet UTF-7"),
    };
const ENGINE: GeneralPurpose = GeneralPurpose::new(
    &ALPHABET,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(true),
);

/// Un nom mal encodé est rendu tel quel : mieux vaut un nom brut qu'un dossier ignoré.
pub(crate) fn decode(name: &str) -> String {
    try_decode(name).unwrap_or_else(|| name.to_owned())
}

fn try_decode(mut rest: &str) -> Option<String> {
    let mut out = String::with_capacity(rest.len());
    while let Some((plain, after)) = rest.split_once('&') {
        out.push_str(plain);
        let (encoded, tail) = after.split_once('-')?;
        rest = tail;
        if encoded.is_empty() {
            out.push('&');
            continue;
        }
        let bytes = ENGINE.decode(encoded).ok()?;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c));
        for c in char::decode_utf16(units) {
            out.push(c.ok()?);
        }
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modified_utf7() {
        assert_eq!(decode("INBOX"), "INBOX");
        assert_eq!(decode("&AMk-t&AOk-"), "Été");
        assert_eq!(decode("A &- B"), "A & B");
        assert_eq!(
            decode("~peter/mail/&U,BTFw-/&ZeVnLIqe-"),
            "~peter/mail/台北/日本語"
        );
        assert_eq!(decode("&2D3eAA-"), "😀");
        for broken in ["&abc", "&!!-", "&AA-", "&2D0-"] {
            assert_eq!(decode(broken), broken);
        }
    }
}
