mod common;

use common::*;
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        headers: usize,
        len: usize,
        line: usize,
        crlf: bool,
        damage: Option<(usize, u8)>,
        seed: u64,
    },
    Multi {
        boundary: usize,
        kind: usize,
        closed: bool,
        children: Vec<Node>,
    },
    Message(Box<Node>),
}

const BOUNDARIES: [&str; 5] = ["b", "bb", "b--", "--b", "=_x y"];
const HEADERS: [&str; 10] = [
    "Content-Type: application/pdf\nContent-Transfer-Encoding: base64",
    "Content-Type: text/plain; charset=iso-8859-1\nContent-Transfer-Encoding: quoted-printable",
    "Content-Type: text/html",
    "Content-Type: image/png;\n name*0*=utf-8''%C3%A9;\n name*1=\"a.png\"\nContent-ID: <c@d>\nContent-Transfer-Encoding: BASE64",
    "Content-Disposition: attachment; filename=\"=?gb18030?B?sOI=?=\"\nContent-Transfer-Encoding: 8bit",
    "Content-Type: message/rfc822\nContent-Transfer-Encoding: base64",
    "Content-Type: text/calendar",
    "Subject: =?koi8-r?Q?=F0?=\n Re: x\nDate: Mon, 1 Jan 99999 99:99:99 +9999\nFrom: <a@B.com>, g: c@d;",
    "Content-Type: multipart/mixed",
    "",
];

fn node() -> impl Strategy<Value = Node> {
    let leaf = (
        0..HEADERS.len(),
        prop::sample::select(vec![0usize, 1, 57, 1023, 1024, 1500, 4000, 40_000]),
        prop::sample::select(vec![1usize, 4, 60, 76, 77, 5000]),
        any::<bool>(),
        proptest::option::of((any::<usize>(), any::<u8>())),
        any::<u64>(),
    )
        .prop_map(|(headers, len, line, crlf, damage, seed)| Node::Leaf {
            headers,
            len,
            line,
            crlf,
            damage,
            seed,
        });
    leaf.prop_recursive(5, 24, 4, |inner| {
        prop_oneof![
            (
                0..BOUNDARIES.len(),
                0..4usize,
                any::<bool>(),
                prop::collection::vec(inner.clone(), 0..4)
            )
                .prop_map(|(boundary, kind, closed, children)| Node::Multi {
                    boundary,
                    kind,
                    closed,
                    children
                }),
            inner.prop_map(|n| Node::Message(Box::new(n))),
        ]
    })
}

fn render(node: &Node, out: &mut Vec<u8>) {
    match node {
        Node::Leaf {
            headers,
            len,
            line,
            crlf,
            damage,
            seed,
        } => {
            let eol = if *crlf { "\r\n" } else { "\n" };
            let h = HEADERS[*headers];
            if !h.is_empty() {
                out.extend(h.replace('\n', eol).bytes());
                out.extend(eol.bytes());
            }
            out.extend(eol.bytes());
            let data = noise(*len, *seed);
            let mut body = if h.to_ascii_lowercase().contains("base64") {
                b64(&data, *line, eol)
            } else {
                data
            };
            if let Some((at, byte)) = damage
                && !body.is_empty()
            {
                let at = at % body.len();
                match byte % 4 {
                    0 => body[at] = *byte,
                    1 => body.insert(at, b" \n\r="[usize::from(*byte / 4) % 4]),
                    2 => body.truncate(at),
                    _ => body.extend_from_slice(eol.as_bytes()),
                }
            }
            out.extend(body);
        }
        Node::Multi {
            boundary,
            kind,
            closed,
            children,
        } => {
            let b = BOUNDARIES[*boundary];
            let sub = ["mixed", "related", "alternative", "digest"][*kind];
            out.extend(
                format!("Content-Type: multipart/{sub}; boundary=\"{b}\"\r\n\r\npreambule\n")
                    .bytes(),
            );
            for child in children {
                out.extend(format!("\r\n--{b}\r\n").bytes());
                render(child, out);
            }
            if *closed {
                out.extend(format!("\n--{b}-- \r\nepilogue").bytes());
            }
        }
        Node::Message(inner) => {
            out.extend(b"Content-Type: message/rfc822\r\n\r\nSubject: joint\n");
            render(inner, out);
        }
    }
}

/// Coupures, répétitions et octets parasites sur le message entier.
fn mutated() -> impl Strategy<Value = Vec<u8>> {
    (
        node(),
        prop::collection::vec(
            (
                any::<prop::sample::Index>(),
                prop::sample::select(vec![
                    "",
                    "\n",
                    "\r",
                    "--b",
                    "--b--\r\n",
                    "\0",
                    "\u{202e}",
                    "=",
                    "From x\n",
                    ":",
                ]),
                any::<bool>(),
            ),
            0..4,
        ),
    )
        .prop_map(|(node, edits)| {
            let mut out = Vec::new();
            render(&node, &mut out);
            for (at, text, cut) in edits {
                let at = at.index(out.len() + 1);
                if cut {
                    out.truncate(at);
                }
                let at = at.min(out.len());
                out.splice(at..at, text.bytes());
            }
            out
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn any_bytes(raw in prop::collection::vec(any::<u8>(), 0..3000)) {
        check_all(&raw);
    }

    #[test]
    fn header_like_bytes(raw in "(Content-Type|Content-Disposition|Content-Transfer-Encoding|Subject|From|To|Date|Message-ID|References|boundary|--|multipart/mixed|message/rfc822|base64|=\\?|\\?=|\\?q\\?|utf-8|\\*0\\*=|''|%|\"|;|:|=|<|>|@|,|\\\\|/| |\r|\n|é|a|1|\\+){0,120}") {
        check_all(raw.as_bytes());
    }

    #[test]
    fn damaged_mime(raw in mutated()) {
        check_all(&raw);
    }
}

#[test]
fn empty_message() {
    check_all(b"");
    assert!(arcmail_mime::split(b"").parts.is_empty());
}
