//! Mesures sur des messages générés. Non lancé avec la suite :
//! `cargo test -p arcmail-search --release --test bench -- --ignored --nocapture`
//! `ARCMAIL_BENCH_MESSAGES` change le volume (100 000 par défaut).
#![allow(clippy::unwrap_used)]

use arcmail_core::{AccountId, Address, ArchiveId, FolderId, MessageId};
use arcmail_search::{
    AttachmentKind, IndexAttachment, IndexDoc, Location, Query, SearchIndex, Sort,
};
use std::fs;
use std::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    /// Rangs tirés à peu près comme dans une langue : quelques mots très fréquents, une longue queue.
    fn zipf(&mut self, n: usize) -> usize {
        let u = (self.next() % 1_000_000) as f64 / 1_000_000.0;
        (((n as f64).powf(u) - 1.0) as usize).min(n - 1)
    }
}

const SYLLABLES: [&str; 40] = [
    "fac", "tu", "re", "rech", "nung", "con", "trat", "ver", "ein", "ba", "rung", "pa", "ga",
    "men", "to", "zio", "ne", "of", "fre", "ser", "vi", "ce", "liv", "rai", "son", "kun", "de",
    "été", "qui", "lle", "stra", "ße", "cit", "tà", "for", "ward", "ing", "ment", "an", "lö",
];

struct Corpus {
    rng: Rng,
    words: Vec<String>,
    people: Vec<Address>,
    text_bytes: u64,
}

impl Corpus {
    fn new() -> Self {
        let mut rng = Rng(0x5eed_1234_abcd);
        let words = (0..80_000)
            .map(|_| {
                (0..2 + rng.below(3))
                    .map(|_| SYLLABLES[rng.below(SYLLABLES.len())])
                    .collect()
            })
            .collect::<Vec<String>>();
        let people = (0..3000)
            .map(|i| {
                let (first, last) = (&words[i + 100], &words[i + 4000]);
                Address {
                    name: Some(format!("{first} {last}")),
                    address: format!("{first}.{last}@firm{}.example.ch", i % 300),
                }
            })
            .collect();
        Self {
            rng,
            words,
            people,
            text_bytes: 0,
        }
    }

    fn text(&mut self, words: usize) -> String {
        let mut out = String::new();
        for _ in 0..words {
            let n = self.words.len();
            match self.rng.below(60) {
                0 => out.push_str(&format!(
                    "{}-{:04}",
                    2015 + self.rng.below(12),
                    self.rng.below(10_000)
                )),
                1 => out.push_str("l'"),
                _ => {}
            }
            out.push_str(&self.words[self.rng.zipf(n)]);
            out.push(if self.rng.below(12) == 0 { '.' } else { ' ' });
        }
        out
    }

    fn doc(&mut self, id: i64) -> IndexDoc {
        let body_words = 40 + self.rng.below(500);
        let mut body = self.text(body_words);
        if id % 1000 == 0 {
            body.push_str(" réf. CHE-123.456.789");
        }
        let subject_words = 3 + self.rng.below(7);
        let subject = self.text(subject_words);
        let attachments = if self.rng.below(5) == 0 {
            let words = 200 + self.rng.below(1500);
            vec![IndexAttachment {
                filename: Some(format!("{}.pdf", self.text(2))),
                content_type: "application/pdf".into(),
                text: self.text(words),
            }]
        } else {
            Vec::new()
        };
        let person = |c: &mut Self| c.people[c.rng.zipf(c.people.len())].clone();
        let from = vec![person(self)];
        let to = vec![person(self), person(self)];
        let account = i64::try_from(self.rng.below(20)).unwrap();
        let archive = account * 2 + i64::try_from(self.rng.below(2)).unwrap();
        let addresses: usize = from
            .iter()
            .chain(&to)
            .map(|a| a.address.len() + a.name.as_ref().map_or(0, String::len))
            .sum();
        let attached: usize = attachments
            .iter()
            .map(|a| a.text.len() + a.filename.as_ref().map_or(0, String::len))
            .sum();
        self.text_bytes += (body.len() + subject.len() + addresses + attached) as u64;
        IndexDoc {
            message_id: MessageId(id),
            date: 1_400_000_000 + id * 3000,
            size: 2000 + self.rng.next() % 2_000_000,
            locations: vec![Location {
                archive: ArchiveId(archive),
                folder: FolderId(archive * 10 + i64::try_from(self.rng.below(10)).unwrap()),
                account: AccountId(account),
            }],
            subject,
            from,
            to,
            cc: Vec::new(),
            bcc: Vec::new(),
            body,
            attachments,
        }
    }
}

fn dir_size(dir: &std::path::Path) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum()
}

fn measure(index: &SearchIndex, label: &str, query: &Query) {
    let mut times: Vec<Duration> = Vec::new();
    let mut total = 0;
    for _ in 0..21 {
        let start = Instant::now();
        total = index.search(query).unwrap().total;
        times.push(start.elapsed());
    }
    times.sort();
    println!(
        "{label:<28} total {total:>7}  médiane {:>8.2?}  max {:>8.2?}",
        times[10], times[20]
    );
}

#[test]
#[ignore = "long : voir l'en-tête du fichier"]
fn measure_generated_corpus() {
    let count: i64 = std::env::var("ARCMAIL_BENCH_MESSAGES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let mut corpus = Corpus::new();

    let mut indexing = Duration::ZERO;
    let mut id = 1;
    while id <= count {
        let batch: Vec<IndexDoc> = (id..(id + 1000).min(count + 1))
            .map(|i| corpus.doc(i))
            .collect();
        let start = Instant::now();
        index.upsert(batch).unwrap();
        id += 1000;
        if (id - 1) % 10_000 == 0 || id > count {
            index.commit().unwrap();
        }
        indexing += start.elapsed();
    }
    let start = Instant::now();
    index.close().unwrap();
    indexing += start.elapsed();

    let start = Instant::now();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    println!("ouverture avec vérification {:.2?}", start.elapsed());
    let size = dir_size(dir.path());
    let mb = |b: u64| b as f64 / 1e6;
    println!(
        "{count} messages, texte {:.1} Mo, indexation {indexing:.2?} ({:.0} messages/s, {:.1} Mo/s)",
        mb(corpus.text_bytes),
        count as f64 / indexing.as_secs_f64(),
        mb(corpus.text_bytes) / indexing.as_secs_f64()
    );
    println!(
        "index {:.1} Mo, {:.1} % du texte, {} segments",
        mb(size),
        100.0 * size as f64 / corpus.text_bytes as f64,
        index.num_segments()
    );

    let allowed = || Query::new((0..30).map(ArchiveId));
    let q = |text: &str| {
        let mut q = allowed();
        q.text = text.into();
        q
    };
    let common = corpus.words[1].clone();
    let medium = corpus.words[500].clone();
    let rare = corpus.words[40_000].clone();
    measure(&index, "mot fréquent", &q(&common));
    measure(&index, "mot moyen", &q(&medium));
    measure(&index, "mot rare", &q(&rare));
    measure(
        &index,
        "trois mots",
        &q(&format!("{common} {medium} {}", corpus.words[20])),
    );
    measure(
        &index,
        "expression",
        &q(&format!("\"{common} {}\"", corpus.words[2])),
    );
    measure(&index, "préfixe", &q("fact*"));
    measure(&index, "référence", &q("CHE-123.456.789"));
    measure(&index, "exclusion", &q(&format!("{medium} -{common}")));
    let mut query = q(&medium);
    query.sort = Sort::Newest;
    measure(&index, "mot moyen par date", &query);
    query.cursor = index.search(&query).unwrap().next;
    measure(&index, "page suivante par date", &query);
    let mut query = allowed();
    query.sort = Sort::Newest;
    measure(&index, "tout, par date", &query);
    query.from = Some("@firm1.example.ch".into());
    measure(&index, "domaine expéditeur", &query);
    let mut query = q(&common);
    query.has_attachment = Some(true);
    query.attachment_kinds = vec![AttachmentKind::Pdf];
    query.date_from = Some(1_500_000_000);
    query.folders = (0..100).map(FolderId).collect();
    measure(&index, "mot + 4 filtres", &query);

    let ids: Vec<MessageId> = (1..=count).step_by(5).map(MessageId).collect();
    let start = Instant::now();
    index.delete_messages(&ids).unwrap();
    index.commit().unwrap();
    println!("retrait de {} messages {:.2?}", ids.len(), start.elapsed());
    measure(&index, "mot moyen après retrait", &q(&medium));
    let start = Instant::now();
    index.purge_deleted().unwrap();
    println!(
        "purge {:.2?}, index {:.1} Mo",
        start.elapsed(),
        mb(dir_size(dir.path()))
    );
}
