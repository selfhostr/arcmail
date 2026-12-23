//! Générateur de messages de test, déterministe à partir d'une graine.
//!
//! ```
//! use arcmail_testkit::{Generator, Twist};
//! let mut g = Generator::new(42);
//! let conversation = g.conversation(4); // réponses citées, logo, pièces jointes
//! let inbox = g.mailbox(100);
//! let broken = g.twisted(Twist::DamagedBase64);
//! assert_eq!(conversation.len() + inbox.len(), 104);
//! assert!(!broken.is_empty());
//! ```
//!
//! [`MessageBuilder`] permet de composer un message précis.

mod builder;
mod generator;
mod rng;
mod twist;

pub use builder::{
    Attachment, Charset, MessageBuilder, base64_lines, encode_word, quoted_printable, rfc2822_date,
};
pub use generator::{Document, Generator, TestMessage, content_type};
pub use rng::Rng;
pub use twist::Twist;

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(hay: &[u8], needle: &str) -> bool {
        hay.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    #[test]
    fn same_seed_same_bytes() {
        let run = |seed| {
            let mut g = Generator::new(seed);
            let mut all: Vec<Vec<u8>> = g.mailbox(50).into_iter().map(|m| m.raw).collect();
            all.extend(Twist::ALL.map(|t| g.twisted(t)));
            all
        };
        assert_eq!(run(7), run(7));
        assert_ne!(run(7), run(8));
    }

    #[test]
    fn replies_quote_and_reference() {
        let c = Generator::new(1).conversation(3);
        assert!(contains(&c[2].raw, "References:"));
        assert!(contains(&c[2].raw, "<1.1@example.org>"));
        assert!(c[0].internal_date < c[2].internal_date);
    }

    #[test]
    fn documents_are_wrapped_and_repeated() {
        let docs: Vec<_> = (0..40)
            .map(|i| Document {
                name: format!("d{i}.pdf"),
                data: vec![i; 100],
            })
            .collect();
        let msgs = Generator::new(3).wrap_documents(&docs);
        assert!(msgs.len() > docs.len());
        assert!(msgs.iter().all(|m| contains(&m.raw, "multipart/mixed")));
    }

    #[test]
    fn dates_are_rfc2822() {
        assert_eq!(rfc2822_date(0), "Thu, 1 Jan 1970 00:00:00 +0000");
        assert_eq!(
            rfc2822_date(1_600_000_000),
            "Sun, 13 Sep 2020 12:26:40 +0000"
        );
        assert_eq!(rfc2822_date(951_782_400), "Tue, 29 Feb 2000 00:00:00 +0000");
    }

    #[test]
    fn quoted_printable_keeps_lines_short() {
        let qp = quoted_printable("é = à \r\n".repeat(40).replace("\r\n", "").as_bytes());
        assert!(qp.split(|&b| b == b'\n').all(|l| l.len() <= 77));
        assert_eq!(quoted_printable(b"a \r\n="), b"a=20\r\n=3D");
    }
}
