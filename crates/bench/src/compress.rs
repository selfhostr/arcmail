//! Mesure d'un réglage zstd sur des blocs compressés indépendamment, comme dans un pack.

use anyhow::Result;
use arcmail_testkit::Rng;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Instant;
use zstd::bulk::{Compressor, Decompressor};
use zstd::zstd_safe::CParameter;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub level: i32,
    pub dict: bool,
    pub block_kib: usize,
    pub ldm: bool,
}

/// Blocs prêts à compresser, et le bloc de chaque élément.
pub struct Blocks {
    pub blocks: Vec<Vec<u8>>,
    pub block_of: Vec<usize>,
}

impl Blocks {
    /// Remplit un bloc jusqu'à `target` ; un élément n'est jamais coupé.
    pub fn group<'a>(items: impl Iterator<Item = &'a [u8]>, target: usize) -> Self {
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut block_of = Vec::new();
        for item in items {
            match blocks.last_mut() {
                Some(b) if b.len() + item.len() <= target => b.extend_from_slice(item),
                _ => blocks.push(item.to_vec()),
            }
            block_of.push(blocks.len() - 1);
        }
        Self { blocks, block_of }
    }

    pub fn len_bytes(&self) -> u64 {
        self.blocks.iter().map(|b| b.len() as u64).sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Measure {
    pub input: u64,
    pub output: u64,
    pub ratio: f64,
    /// Mo/s (10^6) sur un cœur, médiane de trois passes.
    pub comp_mb_s: f64,
    pub decomp_mb_s: f64,
    /// Contexte zstd (dictionnaire compris), hors tampons de bloc.
    pub comp_mem: usize,
    /// Fenêtre et contexte de décompression d'une lecture : un bloc décompressé en mémoire.
    pub read_mem: usize,
    pub read_median_us: f64,
    pub read_p99_us: f64,
}

fn compressor(cfg: Config, dict: Option<&[u8]>) -> Result<Compressor<'static>> {
    let mut c = match dict {
        Some(d) => Compressor::with_dictionary(cfg.level, d)?,
        None => Compressor::new(cfg.level)?,
    };
    if cfg.ldm {
        c.set_parameter(CParameter::EnableLongDistanceMatching(true))?;
        // Sans cela la fenêtre des niveaux bas est plus petite que le bloc et LDM ne sert à rien.
        let log = (cfg.block_kib * 1024)
            .next_power_of_two()
            .ilog2()
            .clamp(18, 27);
        c.set_parameter(CParameter::WindowLog(log))?;
    }
    Ok(c)
}

pub fn median(mut v: Vec<f64>) -> f64 {
    percentile(&mut v, 50)
}

fn percentile(v: &mut [f64], p: usize) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) * p).div_ceil(100)]
}

/// Indices de blocs répartis sur tout l'ensemble, jusqu'à `budget` octets (au moins un).
fn spread(blocks: &[Vec<u8>], budget: usize) -> Vec<usize> {
    let total: usize = blocks.iter().map(Vec::len).sum();
    let step = (total / budget.max(1)).max(1);
    let mut used = 0;
    let mut out = Vec::new();
    for i in (step / 2..blocks.len()).step_by(step) {
        if used >= budget {
            break;
        }
        used += blocks[i].len();
        out.push(i);
    }
    if out.is_empty() && !blocks.is_empty() {
        out.push(0);
    }
    out
}

/// `speed_budget` : octets recompressés trois fois sur un seul fil pour mesurer la vitesse.
pub fn measure(
    data: &Blocks,
    cfg: Config,
    dict: Option<&[u8]>,
    speed_budget: usize,
) -> Result<Measure> {
    let dict = if cfg.dict { dict } else { None };
    let compressed: Vec<Vec<u8>> = data
        .blocks
        .par_iter()
        .map_init(
            || compressor(cfg, dict),
            |c, b| match c {
                Ok(c) => Ok(c.compress(b)?),
                Err(e) => Err(anyhow::anyhow!("zstd : {e}")),
            },
        )
        .collect::<Result<_>>()?;

    let mut c = compressor(cfg, dict)?;
    let subset = spread(&data.blocks, speed_budget);
    let subset_bytes: usize = subset.iter().map(|&i| data.blocks[i].len()).sum();
    let mut speeds = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        for &i in &subset {
            std::hint::black_box(c.compress(&data.blocks[i])?);
        }
        speeds.push(subset_bytes as f64 / 1e6 / t.elapsed().as_secs_f64());
    }
    let comp_mem = c.context_mut().sizeof();

    let mut d = match dict {
        Some(d) => Decompressor::with_dictionary(d)?,
        None => Decompressor::new()?,
    };
    let input = data.len_bytes();
    let mut dspeeds = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        for (z, raw) in compressed.iter().zip(&data.blocks) {
            std::hint::black_box(d.decompress(z, raw.len())?);
        }
        dspeeds.push(input as f64 / 1e6 / t.elapsed().as_secs_f64());
    }

    // Lecture d'un élément au hasard : tout son bloc est décompressé.
    let mut rng = Rng::new(0xA7C);
    let mut reads = Vec::new();
    for _ in 0..if data.block_of.is_empty() { 0 } else { 500 } {
        let b = data.block_of[rng.below(data.block_of.len())];
        let mut times = Vec::new();
        for _ in 0..3 {
            let t = Instant::now();
            std::hint::black_box(d.decompress(&compressed[b], data.blocks[b].len())?);
            times.push(t.elapsed().as_secs_f64() * 1e6);
        }
        reads.push(median(times));
    }
    let largest = data.blocks.iter().map(Vec::len).max().unwrap_or(0);
    let output: u64 = compressed.iter().map(|z| z.len() as u64).sum();
    Ok(Measure {
        input,
        output,
        ratio: input as f64 / output.max(1) as f64,
        comp_mb_s: median(speeds),
        decomp_mb_s: median(dspeeds),
        comp_mem,
        read_mem: largest + zstd::zstd_safe::DCtx::create().sizeof(),
        read_median_us: percentile(&mut reads, 50),
        read_p99_us: percentile(&mut reads, 99),
    })
}

/// Gain par fichier d'un type de pièce jointe.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TypeStats {
    pub files: u64,
    pub bytes: u64,
    pub zstd3: u64,
    pub zstd19: u64,
    /// Fichiers que zstd-19 réduit de moins de 3 %.
    pub useless: u64,
    /// Sonde : zstd-1 sur les 64 premiers Kio ; sous 3 % de gain, on stocke tel quel.
    pub probe_skipped: u64,
    pub probe_skipped_bytes: u64,
    /// Ce que zstd-19 aurait gagné sur les fichiers écartés par la sonde.
    pub probe_lost: u64,
    /// Autre sonde : zstd-3 sur le fichier entier, sous 3 % de gain on stocke tel quel.
    #[serde(default)]
    pub whole_skipped_bytes: u64,
    #[serde(default)]
    pub whole_lost: u64,
    #[serde(default)]
    pub zstd19_seconds_whole_skipped: f64,
    pub zstd19_seconds: f64,
    pub zstd19_seconds_skipped: f64,
}

pub fn type_stats(files: &[&[u8]]) -> Result<TypeStats> {
    let one = |data: &&[u8]| -> Result<TypeStats> {
        let len = data.len() as u64;
        let z3 = zstd::bulk::compress(data, 3)?.len() as u64;
        let t = Instant::now();
        let z19 = zstd::bulk::compress(data, 19)?.len() as u64;
        let seconds = t.elapsed().as_secs_f64();
        let head = &data[..data.len().min(64 * 1024)];
        let skip = zstd::bulk::compress(head, 1)?.len() * 100 > head.len() * 97;
        let whole = z3 * 100 > len * 97;
        Ok(TypeStats {
            files: 1,
            bytes: len,
            zstd3: z3.min(len),
            zstd19: z19.min(len),
            useless: u64::from(z19 * 100 > len * 97),
            probe_skipped: u64::from(skip),
            probe_skipped_bytes: if skip { len } else { 0 },
            probe_lost: if skip { len.saturating_sub(z19) } else { 0 },
            whole_skipped_bytes: if whole { len } else { 0 },
            whole_lost: if whole { len.saturating_sub(z19) } else { 0 },
            zstd19_seconds_whole_skipped: if whole { seconds } else { 0.0 },
            zstd19_seconds: seconds,
            zstd19_seconds_skipped: if skip { seconds } else { 0.0 },
        })
    };
    let all: Vec<TypeStats> = files.par_iter().map(one).collect::<Result<_>>()?;
    Ok(all.into_iter().fold(TypeStats::default(), |mut a, b| {
        a.files += b.files;
        a.bytes += b.bytes;
        a.zstd3 += b.zstd3;
        a.zstd19 += b.zstd19;
        a.useless += b.useless;
        a.probe_skipped += b.probe_skipped;
        a.probe_skipped_bytes += b.probe_skipped_bytes;
        a.probe_lost += b.probe_lost;
        a.whole_skipped_bytes += b.whole_skipped_bytes;
        a.whole_lost += b.whole_lost;
        a.zstd19_seconds_whole_skipped += b.zstd19_seconds_whole_skipped;
        a.zstd19_seconds += b.zstd19_seconds;
        a.zstd19_seconds_skipped += b.zstd19_seconds_skipped;
        a
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_respect_target_and_keep_items_whole() {
        let items: [&[u8]; 4] = [&[1; 60], &[2; 60], &[3; 300], &[4; 10]];
        let b = Blocks::group(items.into_iter(), 128);
        assert_eq!(b.block_of, [0, 0, 1, 2]);
        assert_eq!(b.blocks[1].len(), 300);
        assert_eq!(b.len_bytes(), 430);
    }

    #[test]
    fn measure_compresses_and_reads_back() {
        let mut g = arcmail_testkit::Generator::new(2);
        let msgs = g.mailbox(200);
        let blocks = Blocks::group(msgs.iter().map(|m| m.raw.as_slice()), 64 * 1024);
        for ldm in [false, true] {
            let cfg = Config {
                level: 3,
                dict: true,
                block_kib: 64,
                ldm,
            };
            let dict = msgs[0].raw.clone();
            let m = measure(&blocks, cfg, Some(&dict), 1 << 20).unwrap();
            assert!(m.ratio > 1.0);
            assert!(m.comp_mem > 0 && m.read_median_us > 0.0);
        }
    }

    #[test]
    fn probe_skips_random_data_only() {
        let random = arcmail_testkit::Rng::new(1).bytes(100_000);
        let text = vec![b'a'; 100_000];
        let s = type_stats(&[&random, &text]).unwrap();
        assert_eq!((s.files, s.probe_skipped, s.useless), (2, 1, 1));
        assert_eq!(s.probe_skipped_bytes, 100_000);
        assert_eq!(s.whole_skipped_bytes, 100_000);
    }
}
