use anyhow::{Context, Result, bail};
use arcmail_bench::compress::{Blocks, Config, measure, type_stats};
use arcmail_bench::corpus::{Corpus, Item, load};
use arcmail_bench::report::{Record, append, markdown, read};
use arcmail_testkit::{Document, Generator, Rng};
use clap::{Parser, Subcommand};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(about = "Mesures de compression et de déduplication d'Arcmail")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Mesure le corpus, par tranches : chaque résultat est écrit dès qu'il est mesuré et un
    /// nouveau lancement saute ce qui est fait. La dernière ligne dit `TERMINE` ou `RESTE`.
    Run {
        #[arg(long, default_value = "/corpus")]
        corpus: PathBuf,
        /// Dossier des résultats (results.jsonl, report.md).
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 150)]
        sample_mb: usize,
        /// Durée visée d'un passage : plus rien de neuf après 60 % de ce délai.
        #[arg(long, default_value_t = 5)]
        max_minutes: u64,
        #[arg(long, default_value_t = 3)]
        threads: usize,
        /// Passes complètes : `flux:niveau:bloc_kib:dico_kib:ordre:ldm`, ex. `texte:19:4096:112:conversation:0`.
        #[arg(long)]
        full: Vec<String>,
        /// Sans la grille : déduplication, types et passes complètes seulement.
        #[arg(long)]
        no_matrix: bool,
    },
    /// Réécrit le tableau markdown depuis `results.jsonl`.
    Report {
        #[arg(long)]
        out: PathBuf,
    },
    /// Emballe des documents dans des messages (.eml) pour les tests de bout en bout.
    Compose {
        #[arg(long)]
        docs: PathBuf,
        /// Dossier neuf.
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
}

const BLOCKS_KIB: [usize; 4] = [256, 1024, 4096, 8192];
/// Les niveaux chers ne sont mesurés que sur les tailles de bloc plausibles.
const STRONG_BLOCKS_KIB: [usize; 2] = [1024, 4096];
const SEED: u64 = 20_261_221;
const TRAIN_BYTES: usize = 40_000_000;

/// Sous-ensemble d'un flux, dans un ordre donné.
struct Stream<'a> {
    items: Vec<(&'a Item, u32)>,
    archive_of: &'a [(u32, i64)],
}

impl Stream<'_> {
    /// Éléments rangés par boîte puis date, ou par boîte puis conversation puis date.
    fn ordered(&self, order: &str) -> Vec<&[u8]> {
        let mut v: Vec<_> = self.items.iter().enumerate().collect();
        v.sort_by_key(|(seq, (item, core))| {
            let (archive, first) = self.archive_of[item.unit as usize];
            match order {
                "arrivée" => (archive, item.date, 0, 0, *seq),
                "conversation" => (archive, first, item.unit, item.date, *seq),
                _ => (archive, 0, *core, item.date, *seq),
            }
        });
        v.into_iter().map(|(_, (i, _))| i.data.as_slice()).collect()
    }
}

struct Runner {
    results: PathBuf,
    done: HashSet<String>,
    deadline: Instant,
    /// Un réglage n'a pas été lancé faute de temps.
    left: bool,
}

fn key(stream: &str, set: &str, order: &str, dict_kib: usize, c: Config) -> String {
    format!(
        "{stream}:{set}:{order}:{dict_kib}:{}:{}:{}",
        c.level, c.block_kib, c.ldm
    )
}

impl Runner {
    fn expired(&mut self) -> bool {
        self.left |= Instant::now() >= self.deadline;
        self.left
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        stream: &str,
        set: &str,
        order: &str,
        items: &[&[u8]],
        cache: &mut BTreeMap<(String, usize), Blocks>,
        cfg: Config,
        dict: Option<&[u8]>,
    ) -> Result<()> {
        let dict_kib = if cfg.dict {
            dict.map_or(0, |d| d.len().div_ceil(1024))
        } else {
            0
        };
        let k = key(stream, set, order, dict_kib, cfg);
        if self.done.contains(&k) || self.expired() {
            return Ok(());
        }
        let blocks = cache
            .entry((order.to_string(), cfg.block_kib))
            .or_insert_with(|| Blocks::group(items.iter().copied(), cfg.block_kib * 1024));
        // Les niveaux chers sont chronométrés sur moins de données.
        let budget = if cfg.level >= 19 { 8 << 20 } else { 32 << 20 };
        let m = measure(blocks, cfg, dict, budget)?;
        eprintln!("{k} taux {:.3} {:.1} Mo/s", m.ratio, m.comp_mb_s);
        append(
            &self.results,
            &Record::Run {
                stream: stream.into(),
                set: set.into(),
                order: order.into(),
                dict_kib,
                config: cfg,
                measure: m,
            },
        )?;
        self.done.insert(k);
        Ok(())
    }
}

/// Entraîne un dictionnaire sur les éléments d'entraînement (64 Kio au plus par élément).
fn train(items: &[&Item], size: usize) -> Result<Vec<u8>> {
    let samples: Vec<&[u8]> = items
        .iter()
        .map(|i| &i.data[..i.data.len().min(64 * 1024)])
        .collect();
    zstd::dict::from_samples(&samples, size).context("entraînement du dictionnaire")
}

fn run_all(
    corpus: &Corpus,
    out: &Path,
    sample_mb: usize,
    full: &[String],
    matrix: bool,
    deadline: Instant,
) -> Result<bool> {
    let results = out.join("results.jsonl");
    let previous = read(&results)?;
    let done = previous
        .iter()
        .map(|r| match r {
            Record::Dedup { source, .. } => format!("dedup:{source}"),
            Record::Sample { stream, .. } => format!("sample:{stream}"),
            Record::Types { source, label, .. } => format!("types:{source}:{label}"),
            Record::Run {
                stream,
                set,
                order,
                dict_kib,
                config,
                ..
            } => key(stream, set, order, *dict_kib, *config),
        })
        .collect();
    let mut runner = Runner {
        results,
        done,
        deadline,
        left: false,
    };

    for (source, stats) in &corpus.stats {
        if !runner.done.contains(&format!("dedup:{source}")) {
            append(
                &runner.results,
                &Record::Dedup {
                    source: source.clone(),
                    stats: stats.clone(),
                },
            )?;
        }
    }

    // Conversations tirées au hasard : d'abord celles du dictionnaire, puis celles mesurées.
    let mut units: Vec<usize> = (0..corpus.units.len()).collect();
    Rng::new(SEED).shuffle(&mut units);
    let mut text_of = vec![Vec::new(); corpus.units.len()];
    for (i, item) in corpus.text.iter().enumerate() {
        text_of[item.unit as usize].push(i);
    }
    let mut attach_of = vec![Vec::new(); corpus.units.len()];
    for item in &corpus.attach {
        attach_of[item.unit as usize].push(item);
    }
    let limit = sample_mb * 1_000_000;
    let (mut train_items, mut train_bytes) = (Vec::new(), 0);
    let (mut text, mut text_bytes) = (Vec::new(), 0);
    let (mut attach, mut attach_bytes) = (Vec::new(), 0);
    for &u in &units {
        if train_bytes < TRAIN_BYTES {
            for &i in &text_of[u] {
                train_bytes += corpus.text[i].data.len();
                train_items.push(&corpus.text[i]);
            }
            continue;
        }
        if text_bytes < limit {
            for &i in &text_of[u] {
                text_bytes += corpus.text[i].data.len();
                text.push((&corpus.text[i], corpus.core_units[i]));
            }
        }
        if attach_bytes < limit {
            for &item in &attach_of[u] {
                attach_bytes += item.data.len();
                attach.push((item, 0));
            }
        }
    }
    let trained: HashSet<u32> = train_items.iter().map(|i| i.unit).collect();
    let archive_of: Vec<(u32, i64)> = corpus
        .units
        .iter()
        .map(|u| (u.archive, u.first_date))
        .collect();
    let text = Stream {
        items: text,
        archive_of: &archive_of,
    };
    let attach = Stream {
        items: attach,
        archive_of: &archive_of,
    };
    let total = |v: &[Item]| v.iter().map(|i| i.data.len() as u64).sum::<u64>();
    for (name, s, all, trained) in [
        ("texte", &text, &corpus.text, train_bytes),
        ("pj", &attach, &corpus.attach, 0),
    ] {
        if !runner.done.contains(&format!("sample:{name}")) {
            append(
                &runner.results,
                &Record::Sample {
                    stream: name.into(),
                    items: s.items.len() as u64,
                    bytes: s.items.iter().map(|(i, _)| i.data.len() as u64).sum(),
                    of_items: all.len() as u64,
                    of_bytes: total(all),
                    train_bytes: trained as u64,
                },
            )?;
        }
    }
    types(corpus, &mut runner)?;

    // Gardés sur disque : l'entraînement coûte à chaque tranche.
    let dict = cached_dict(out, &train_items, 112 * 1024)?;
    let big_dict = cached_dict(out, &train_items, 1024 * 1024)?;

    if matrix {
        // Niveaux bon marché sur toute la grille, puis les chers sur 1 et 4 Mio, puis 22.
        for (levels, blocks) in [
            (&[3, 9][..], &BLOCKS_KIB[..]),
            (&[19][..], &STRONG_BLOCKS_KIB[..]),
            (&[22][..], &STRONG_BLOCKS_KIB[..]),
        ] {
            for order in ["conversation", "arrivée"] {
                for (stream, data, dicts) in [
                    ("texte", &text, &[true, false][..]),
                    ("pj", &attach, &[false][..]),
                ] {
                    if stream == "pj" && levels == [22] {
                        continue;
                    }
                    let items = data.ordered(order);
                    for &block_kib in blocks.iter().rev() {
                        let mut cache = BTreeMap::new();
                        for &level in levels {
                            for &d in dicts {
                                if level == 22 && level22_useless(&runner.results)? {
                                    continue;
                                }
                                let cfg = Config {
                                    level,
                                    dict: d,
                                    block_kib,
                                    ldm: false,
                                };
                                runner.run(
                                    stream,
                                    "sample",
                                    order,
                                    &items,
                                    &mut cache,
                                    cfg,
                                    Some(&dict),
                                )?;
                            }
                        }
                    }
                }
            }
        }
        // Compléments : dictionnaire de 1 Mio, et tri selon la seule clé de `core`.
        for (order, data_dict) in [("conversation", &big_dict), ("conversation-core", &dict)] {
            let items = text.ordered(order);
            for block_kib in STRONG_BLOCKS_KIB {
                let mut cache = BTreeMap::new();
                for level in [3, 19] {
                    let cfg = Config {
                        level,
                        dict: true,
                        block_kib,
                        ldm: false,
                    };
                    runner.run(
                        "texte",
                        "sample",
                        order,
                        &items,
                        &mut cache,
                        cfg,
                        Some(data_dict),
                    )?;
                }
            }
        }
        // LDM seulement sur les deux meilleurs réglages de chaque flux, une fois la grille finie.
        if !runner.left {
            for (stream, data) in [("texte", &text), ("pj", &attach)] {
                for (order, dict_kib, config) in best_two(&runner.results, stream)? {
                    let cfg = Config {
                        ldm: true,
                        ..config
                    };
                    let d = if dict_kib > 256 { &big_dict } else { &dict };
                    let items = data.ordered(&order);
                    runner.run(
                        stream,
                        "sample",
                        &order,
                        &items,
                        &mut BTreeMap::new(),
                        cfg,
                        Some(d),
                    )?;
                }
            }
        }
    }

    // Passes complètes : tout le flux sauf les conversations d'entraînement, pour que le
    // dictionnaire ne soit jamais mesuré sur ce qu'il a appris.
    let all_text = Stream {
        items: corpus
            .text
            .iter()
            .zip(&corpus.core_units)
            .filter(|(i, _)| !trained.contains(&i.unit))
            .map(|(i, &c)| (i, c))
            .collect(),
        archive_of: &archive_of,
    };
    let all_attach = Stream {
        items: corpus.attach.iter().map(|i| (i, 0)).collect(),
        archive_of: &archive_of,
    };
    for spec in full {
        let f: Vec<&str> = spec.split(':').collect();
        let [stream, level, block, dict_kib, order, ldm] = f[..] else {
            bail!("passe complète mal formée : {spec}");
        };
        let data = match stream {
            "texte" => &all_text,
            "pj" => &all_attach,
            _ => bail!("flux inconnu : {stream}"),
        };
        let dict_kib: usize = dict_kib.parse()?;
        let cfg = Config {
            level: level.parse()?,
            dict: dict_kib > 0,
            block_kib: block.parse()?,
            ldm: ldm == "1",
        };
        let d = if dict_kib > 256 { &big_dict } else { &dict };
        let items = data.ordered(order);
        runner.run(
            stream,
            "full",
            order,
            &items,
            &mut BTreeMap::new(),
            cfg,
            Some(d),
        )?;
    }
    Ok(!runner.left)
}

fn cached_dict(out: &Path, items: &[&Item], size: usize) -> Result<Vec<u8>> {
    let path = out.join(format!("dict-{}k.bin", size / 1024));
    if path.exists() {
        return std::fs::read(&path).context("lecture du dictionnaire");
    }
    let dict = train(items, size)?;
    // Écrit à côté puis renommé : une tranche coupée ne laisse pas un dictionnaire tronqué.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &dict)?;
    std::fs::rename(&tmp, &path)?;
    Ok(dict)
}

/// Vrai dès qu'une mesure au niveau 22 ne bat pas son équivalent au niveau 19 de plus de 1 %.
fn level22_useless(results: &Path) -> Result<bool> {
    let records = read(results)?;
    let runs: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::Run {
                stream,
                set,
                order,
                dict_kib,
                config,
                measure,
            } if set == "sample" => Some((stream, order, dict_kib, *config, measure.ratio)),
            _ => None,
        })
        .collect();
    Ok(runs.iter().filter(|r| r.3.level == 22).any(|a| {
        runs.iter().any(|b| {
            b.3 == Config { level: 19, ..a.3 }
                && (b.0, b.1, b.2) == (a.0, a.1, a.2)
                && a.4 <= b.4 * 1.01
        })
    }))
}

/// Les deux réglages sans LDM au meilleur taux sur l'échantillon.
fn best_two(results: &Path, wanted: &str) -> Result<Vec<(String, usize, Config)>> {
    let mut runs: Vec<_> = read(results)?
        .into_iter()
        .filter_map(|r| match r {
            Record::Run {
                stream,
                set,
                order,
                dict_kib,
                config,
                measure,
            } if stream == wanted && set == "sample" && !config.ldm => {
                Some((measure.ratio, order, dict_kib, config))
            }
            _ => None,
        })
        .collect();
    runs.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(runs.into_iter().take(2).map(|r| (r.1, r.2, r.3)).collect())
}

/// Gain par type, sur 60 Mo au plus par type, tirés au hasard.
fn types(corpus: &Corpus, runner: &mut Runner) -> Result<()> {
    let real = corpus.attach.iter().map(|i| (i.label, i.data.as_slice()));
    let docs = corpus.documents.iter().map(|(l, d)| (*l, d.as_slice()));
    for (source, files) in [
        ("vrais mails", real.collect::<Vec<_>>()),
        ("documents publics", docs.collect()),
    ] {
        let mut by_label: BTreeMap<&str, Vec<&[u8]>> = BTreeMap::new();
        for (label, data) in files {
            by_label.entry(label).or_default().push(data);
        }
        for (label, mut files) in by_label {
            if runner.done.contains(&format!("types:{source}:{label}")) || runner.expired() {
                continue;
            }
            Rng::new(SEED).shuffle(&mut files);
            let mut bytes = 0;
            files.retain(|f| {
                let keep = bytes < 60_000_000;
                bytes += f.len();
                keep
            });
            append(
                &runner.results,
                &Record::Types {
                    source: source.into(),
                    label: label.into(),
                    stats: type_stats(&files)?,
                },
            )?;
        }
    }
    Ok(())
}

fn compose(docs: &Path, out: &Path, seed: u64) -> Result<()> {
    let mut documents = Vec::new();
    for entry in std::fs::read_dir(docs)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.metadata()?.len() <= 20_000_000 {
            documents.push(Document {
                name: entry.file_name().to_string_lossy().into_owned(),
                data: std::fs::read(entry.path())?,
            });
        }
    }
    documents.sort_by(|a, b| a.name.cmp(&b.name));
    std::fs::create_dir(out).context("le dossier de sortie doit être neuf")?;
    let mut g = Generator::new(seed);
    let mut n = 0;
    // Par lots pour ne pas garder tout le corpus composé en mémoire.
    for chunk in documents.chunks(50) {
        for m in g.wrap_documents(chunk) {
            std::fs::write(out.join(format!("c{n:06}.eml")), &m.raw)?;
            n += 1;
        }
    }
    println!(
        "{n} messages composés à partir de {} documents",
        documents.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Run {
            corpus,
            out,
            sample_mb,
            max_minutes,
            threads,
            full,
            no_matrix,
        } => {
            // Marge : le dernier réglage lancé et le rapport finissent après l'échéance.
            let deadline = Instant::now() + Duration::from_secs(max_minutes.saturating_mul(36));
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build_global()?;
            std::fs::create_dir_all(&out)?;
            let corpus = load(&corpus)?;
            if corpus.text.is_empty() {
                bail!("aucun message trouvé dans le corpus");
            }
            let finished = run_all(&corpus, &out, sample_mb, &full, !no_matrix, deadline)?;
            let records = read(&out.join("results.jsonl"))?;
            std::fs::write(out.join("report.md"), markdown(&records))?;
            println!("{}", if finished { "TERMINE" } else { "RESTE" });
        }
        Command::Report { out } => {
            print!("{}", markdown(&read(&out.join("results.jsonl"))?));
        }
        Command::Compose { docs, out, seed } => compose(&docs, &out, seed)?,
    }
    Ok(())
}
