//! Résultats en JSON (une ligne par mesure, pour reprendre après un arrêt) et tableaux markdown.

use crate::compress::{Config, Measure, TypeStats};
use crate::corpus::DedupStats;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    Dedup {
        source: String,
        stats: DedupStats,
    },
    Sample {
        stream: String,
        items: u64,
        bytes: u64,
        of_items: u64,
        of_bytes: u64,
        train_bytes: u64,
    },
    /// `stream` : texte ou pj ; `set` : sample ou full ; `order` : arrivée, conversation,
    /// conversation-core ; `dict_kib` : 0 sans dictionnaire.
    Run {
        stream: String,
        set: String,
        order: String,
        dict_kib: usize,
        config: Config,
        measure: Measure,
    },
    Types {
        source: String,
        label: String,
        stats: TypeStats,
    },
}

pub fn append(path: &Path, r: &Record) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("ouverture de {}", path.display()))?;
    // Termine la ligne tronquée d'une passe tuée, sinon le nouveau résultat s'y collerait.
    let len = f.metadata()?.len();
    if len > 0 {
        let mut last = [0];
        std::os::unix::fs::FileExt::read_exact_at(&std::fs::File::open(path)?, &mut last, len - 1)?;
        if last != *b"\n" {
            let text = std::fs::read(path)?;
            let keep = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            f.set_len(keep as u64)?;
        }
    }
    writeln!(f, "{}", serde_json::to_string(r)?)?;
    Ok(())
}

pub fn read(path: &Path) -> Result<Vec<Record>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path)?;
    // Une passe tuée en pleine écriture laisse une ligne sans fin : elle sera remesurée.
    let complete = text.rfind('\n').map_or("", |i| &text[..i]);
    complete
        .lines()
        .map(|l| serde_json::from_str(l).context("ligne de résultat illisible"))
        .collect()
}

fn mo(v: u64) -> String {
    format!("{:.1}", v as f64 / 1e6)
}

fn pct(part: u64, whole: u64) -> String {
    format!("{:.1} %", 100.0 * (1.0 - part as f64 / whole.max(1) as f64))
}

pub fn markdown(records: &[Record]) -> String {
    let mut out = String::from("## Volumes et déduplication (Mo)\n\n");
    out.push_str("| source | messages | brut | base64 décodé | dédup messages | dédup pièces | les deux | pj | pj uniques |\n|---|--:|--:|--:|--:|--:|--:|--:|--:|\n");
    for r in records {
        if let Record::Dedup { source, stats: s } = r {
            let _ = writeln!(
                out,
                "| {source} | {} ({} différents) | {} | {} (-{}) | {} (-{} du brut) | {} (-{} du décodé) | {} (-{}) | {} | {} |",
                s.messages,
                s.unique_messages,
                mo(s.raw),
                mo(s.decoded),
                pct(s.decoded, s.raw),
                mo(s.raw_message_dedup),
                pct(s.raw_message_dedup, s.raw),
                mo(s.decoded_part_dedup),
                pct(s.decoded_part_dedup, s.decoded),
                mo(s.decoded_both_dedup),
                pct(s.decoded_both_dedup, s.decoded),
                mo(s.attach),
                mo(s.attach_unique),
            );
        }
    }
    out.push_str("\n## Réglages zstd\n\n| flux | jeu | ordre | niveau | bloc | dico | LDM | taux | comp. Mo/s | décomp. Mo/s | mém. comp. Mo | mém. lecture Mo | lecture méd. ms | p99 ms | sortie Mo |\n|---|---|---|--:|--:|--:|---|--:|--:|--:|--:|--:|--:|--:|--:|\n");
    for r in records {
        if let Record::Run {
            stream,
            set,
            order,
            dict_kib,
            config: c,
            measure: m,
        } = r
        {
            let _ = writeln!(
                out,
                "| {stream} | {set} | {order} | {} | {} K | {} | {} | {:.3} | {:.1} | {:.0} | {:.1} | {:.1} | {:.3} | {:.3} | {} |",
                c.level,
                c.block_kib,
                if *dict_kib == 0 {
                    "non".to_string()
                } else {
                    format!("{dict_kib} K")
                },
                if c.ldm { "oui" } else { "non" },
                m.ratio,
                m.comp_mb_s,
                m.decomp_mb_s,
                m.comp_mem as f64 / 1e6,
                m.read_mem as f64 / 1e6,
                m.read_median_us / 1e3,
                m.read_p99_us / 1e3,
                mo(m.output),
            );
        }
    }
    out.push_str("\n## Pièces jointes par type (fichier par fichier)\n\n| source | type | fichiers | Mo | gain zstd-3 | gain zstd-19 | fichiers < 3 % | écartés par la sonde (Mo) | gain perdu (Mo) | temps zstd-19 évité | sonde entière : écartés (Mo) | perdu (Mo) | temps évité |\n|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|\n");
    for r in records {
        if let Record::Types {
            source,
            label,
            stats: s,
        } = r
        {
            let _ = writeln!(
                out,
                "| {source} | {label} | {} | {} | {} | {} | {} | {} ({}) | {} | {:.0} % | {} | {} | {:.0} % |",
                s.files,
                mo(s.bytes),
                pct(s.zstd3, s.bytes),
                pct(s.zstd19, s.bytes),
                s.useless,
                s.probe_skipped,
                mo(s.probe_skipped_bytes),
                mo(s.probe_lost),
                100.0 * s.zstd19_seconds_skipped / s.zstd19_seconds.max(1e-9),
                mo(s.whole_skipped_bytes),
                mo(s.whole_lost),
                100.0 * s.zstd19_seconds_whole_skipped / s.zstd19_seconds.max(1e-9),
            );
        }
    }
    out.push_str("\n## Échantillons\n\n");
    for r in records {
        if let Record::Sample {
            stream,
            items,
            bytes,
            of_items,
            of_bytes,
            train_bytes,
        } = r
        {
            let _ = writeln!(
                out,
                "- {stream} : {items} éléments ({} Mo) sur {of_items} ({} Mo), dictionnaire entraîné sur {} Mo à part.",
                mo(*bytes),
                mo(*of_bytes),
                mo(*train_bytes)
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_truncated_line_is_dropped_and_overwritten() {
        let path = std::env::temp_dir().join(format!("arcmail-bench-{}.jsonl", std::process::id()));
        let r = Record::Sample {
            stream: "texte".into(),
            items: 1,
            bytes: 2,
            of_items: 3,
            of_bytes: 4,
            train_bytes: 5,
        };
        std::fs::write(&path, "").unwrap();
        append(&path, &r).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"{\"kind\":\"samp").unwrap();
        assert_eq!(read(&path).unwrap().len(), 1);
        append(&path, &r).unwrap();
        assert_eq!(read(&path).unwrap().len(), 2);
        std::fs::remove_file(&path).unwrap();
    }
}
