//! Horodatage RFC 3161 : le strict nécessaire en DER.
//!
//! Écrit à la main : la requête est une structure fixe, et de la réponse on ne lit que le statut,
//! l'empreinte, le nonce et la date. La signature et la chaîne de certificats ne sont PAS
//! vérifiées ici : c'est le rôle de `openssl ts -verify` (voir `docs/journal.md`).

use sha2::{Digest, Sha256};

pub const MAX_RESPONSE: usize = 1024 * 1024;

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const OCTETS: u8 = 0x04;
const NULL: u8 = 0x05;
const OID: u8 = 0x06;
const BOOLEAN: u8 = 0x01;
const TIME: u8 = 0x18;
const CONTEXT_0: u8 = 0xa0;

// Contenus DER des identifiants.
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const OID_TST_INFO: &[u8] = &[
    0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x01, 0x04,
];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TspError {
    #[error("réponse d'horodatage illisible : {0}")]
    Der(&'static str),
    #[error("horodatage refusé par l'autorité (statut {status}) : {text}")]
    Rejected { status: u64, text: String },
    #[error("le jeton porte sur une autre empreinte")]
    Imprint,
    #[error("le jeton ne reprend pas le nonce demandé")]
    Nonce,
}

/// Ce qu'on lit d'un jeton accordé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub imprint: [u8; 32],
    pub nonce: Option<u64>,
    /// `GeneralizedTime` tel quel, par exemple `20261221120000Z`.
    pub gen_time: String,
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Encode un élément court : la requête entière tient sous 128 octets.
fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    debug_assert!(len < 128);
    let mut v = vec![tag, u8::try_from(len).unwrap_or(0)];
    for p in parts {
        v.extend_from_slice(p);
    }
    v
}

/// `TimeStampReq` pour une empreinte SHA-256, avec demande du certificat de l'autorité.
pub fn request(imprint: &[u8; 32], nonce: u64) -> Vec<u8> {
    let be = nonce.to_be_bytes();
    let skip = be.iter().position(|&b| b != 0).unwrap_or(7);
    let pad: &[u8] = if be[skip] & 0x80 != 0 { &[0] } else { &[] };
    let algorithm = tlv(SEQUENCE, &[&tlv(OID, &[OID_SHA256]), &tlv(NULL, &[])]);
    let message = tlv(SEQUENCE, &[&algorithm, &tlv(OCTETS, &[imprint])]);
    tlv(
        SEQUENCE,
        &[
            &tlv(INTEGER, &[&[1]]),
            &message,
            &tlv(INTEGER, &[pad, &be[skip..]]),
            &tlv(BOOLEAN, &[&[0xff]]),
        ],
    )
}

/// Lecteur DER borné : longueurs définies seulement, jamais au-delà du tampon.
struct Der<'a>(&'a [u8]);

impl<'a> Der<'a> {
    fn any(&mut self) -> Result<(u8, &'a [u8]), TspError> {
        let short = TspError::Der("élément tronqué");
        let [tag, first, rest @ ..] = self.0 else {
            return Err(short);
        };
        if tag & 0x1f == 0x1f {
            return Err(TspError::Der("étiquette longue non prise en charge"));
        }
        let (len, rest) = match *first {
            n @ 0..=0x7f => (usize::from(n), rest),
            0x81..=0x84 => {
                let n = usize::from(first & 0x7f);
                let (digits, rest) = rest.split_at_checked(n).ok_or(short.clone())?;
                let len = digits
                    .iter()
                    .fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
                (usize::try_from(len).map_err(|_| short.clone())?, rest)
            }
            _ => return Err(TspError::Der("longueur indéfinie ou démesurée")),
        };
        let (body, tail) = rest.split_at_checked(len).ok_or(short)?;
        self.0 = tail;
        Ok((*tag, body))
    }

    fn take(&mut self, tag: u8) -> Result<&'a [u8], TspError> {
        match self.any()? {
            (t, body) if t == tag => Ok(body),
            _ => Err(TspError::Der("structure inattendue")),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }
}

/// Valeur d'un INTEGER positif tenant sur 64 bits.
fn uint(body: &[u8]) -> Option<u64> {
    if body.first().is_none_or(|b| b & 0x80 != 0) {
        return None;
    }
    let skip = body.iter().position(|&b| b != 0).unwrap_or(body.len());
    let digits = &body[skip..];
    (digits.len() <= 8).then(|| {
        digits
            .iter()
            .fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
    })
}

/// Lit un `TimeStampResp` accordé (statut 0 ou 1).
pub fn parse_response(response: &[u8]) -> Result<Token, TspError> {
    if response.len() > MAX_RESPONSE {
        return Err(TspError::Der("réponse trop grosse"));
    }
    let mut outer = Der(response);
    let mut resp = Der(outer.take(SEQUENCE)?);
    if !outer.0.is_empty() {
        return Err(TspError::Der("octets en trop"));
    }

    let mut info = Der(resp.take(SEQUENCE)?);
    let status = uint(info.take(INTEGER)?).ok_or(TspError::Der("statut"))?;
    if status > 1 {
        let mut text = String::new();
        if info.peek() == Some(SEQUENCE) {
            let mut strings = Der(info.take(SEQUENCE)?);
            while let Ok((_, s)) = strings.any() {
                text.extend(
                    String::from_utf8_lossy(s)
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(200),
                );
            }
        }
        return Err(TspError::Rejected { status, text });
    }

    let mut content = Der(resp.take(SEQUENCE)?);
    if content.take(OID)? != OID_SIGNED_DATA {
        return Err(TspError::Der("le jeton n'est pas un SignedData"));
    }
    let mut explicit = Der(content.take(CONTEXT_0)?);
    let mut signed = Der(explicit.take(SEQUENCE)?);
    signed.take(INTEGER)?;
    signed.take(SET)?;
    let mut encap = Der(signed.take(SEQUENCE)?);
    if encap.take(OID)? != OID_TST_INFO {
        return Err(TspError::Der("le contenu signé n'est pas un TSTInfo"));
    }
    let mut wrapped = Der(encap.take(CONTEXT_0)?);
    let mut tst = Der(Der(wrapped.take(OCTETS)?).take(SEQUENCE)?);

    tst.take(INTEGER)?;
    tst.take(OID)?;
    let mut message = Der(tst.take(SEQUENCE)?);
    let mut algorithm = Der(message.take(SEQUENCE)?);
    if algorithm.take(OID)? != OID_SHA256 {
        return Err(TspError::Imprint);
    }
    let imprint = <[u8; 32]>::try_from(message.take(OCTETS)?).map_err(|_| TspError::Imprint)?;
    tst.take(INTEGER)?; // numéro de série, souvent plus long que 64 bits
    let gen_time =
        String::from_utf8(tst.take(TIME)?.to_vec()).map_err(|_| TspError::Der("date illisible"))?;
    let mut nonce = None;
    while !tst.0.is_empty() {
        let (tag, body) = tst.any()?;
        if tag == INTEGER {
            nonce = Some(uint(body).ok_or(TspError::Nonce)?);
        }
    }
    Ok(Token {
        imprint,
        nonce,
        gen_time,
    })
}

/// Contrôle qu'une réponse répond bien à notre requête.
pub fn check_response(response: &[u8], imprint: &[u8; 32], nonce: u64) -> Result<Token, TspError> {
    let token = parse_response(response)?;
    if token.imprint != *imprint {
        return Err(TspError::Imprint);
    }
    if token.nonce != Some(nonce) {
        return Err(TspError::Nonce);
    }
    Ok(token)
}
