//! Extraction dans un sous-processus jetable : mémoire bornée, délai imposé, aucun secret hérité.
//!
//! Protocole, entiers en petit-boutiste. Requête sur l'entrée standard : magie, les sept limites,
//! type, nom (facultatif), contenu. Réponse sur la sortie standard : magie, longueur, résultat.

use crate::{Extraction, Limits, SkipReason, Skipped, extract};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Premier argument qui fait du binaire un sous-processus d'extraction.
pub const WORKER_ARG: &str = "__arcmail-extract-worker";

const REQUEST: &[u8; 4] = b"AXQ1";
const RESPONSE: &[u8; 4] = b"AXR1";
const MAX_HINT: usize = 4096;
/// Place pour la liste des éléments ignorés, en plus du texte.
const MAX_EXTRA: usize = 1 << 20;
/// Marge laissée au sous-processus pour rendre un résultat tronqué avant d'être tué.
const GRACE: Duration = Duration::from_secs(5);

/// Lance une extraction par sous-processus. Sans état : partageable entre fils d'exécution.
#[derive(Clone, Debug)]
pub struct ExtractWorker {
    program: PathBuf,
    args: Vec<OsString>,
    limits: Limits,
    grace: Duration,
}

impl ExtractWorker {
    /// Relance l'exécutable courant, qui doit appeler [`run_worker`] quand son premier argument
    /// est [`WORKER_ARG`].
    pub fn new(limits: Limits) -> io::Result<Self> {
        Ok(Self::with_command(
            std::env::current_exe()?,
            vec![WORKER_ARG.into()],
            limits,
        ))
    }

    pub fn with_command(program: PathBuf, args: Vec<OsString>, limits: Limits) -> Self {
        Self {
            program,
            args,
            limits,
            grace: GRACE,
        }
    }

    /// Délai accordé après `max_duration` avant de tuer le sous-processus.
    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Bloquant. La mort, le blocage ou l'excès du sous-processus rendent [`Extraction::Failed`].
    pub fn extract(
        &self,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> Extraction {
        if len64(content.len()) > self.limits.max_input {
            return fail("limite : pièce jointe trop grande");
        }
        self.run(content, content_type, filename)
            .unwrap_or_else(|reason| Extraction::Failed { reason })
    }

    fn run(
        &self,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> Result<Extraction, String> {
        let request = encode_request(&self.limits, content, content_type, filename);
        let deadline = self
            .limits
            .max_duration
            .checked_add(self.grace)
            .and_then(|d| Instant::now().checked_add(d))
            .ok_or("durée limite invalide")?;
        // Environnement vide : un analyseur détourné ne doit trouver aucune clé.
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("sous-processus impossible à lancer : {}", e.kind()))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(stop(&mut child, "sous-processus sans tubes"));
        };
        let max = u64::try_from(self.limits.max_text.saturating_add(MAX_EXTRA)).unwrap_or(u64::MAX);
        let (sender, receiver) = mpsc::channel();
        // Deux fils détachés : un petit-fils qui garderait un tube ne doit pas nous bloquer.
        let io = std::thread::Builder::new()
            .spawn(move || stdin.write_all(&request))
            .and_then(|_writer| {
                std::thread::Builder::new().spawn(move || {
                    let mut output = Vec::new();
                    let read = stdout.take(max).read_to_end(&mut output);
                    // L'appelant a pu abandonner : il n'y a alors personne à prévenir.
                    sender.send(read.map(|_| output)).ok();
                })
            });
        if io.is_err() {
            return Err(stop(&mut child, "fil d'exécution impossible à créer"));
        }
        let output = match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Ok(output)) => output,
            Ok(Err(_)) => return Err(stop(&mut child, "réponse illisible")),
            Err(_) => return Err(stop(&mut child, "délai dépassé, sous-processus arrêté")),
        };
        let status = wait(&mut child, deadline)?;
        if let Some(signal) = status.signal() {
            return Err(format!(
                "sous-processus tué (signal {signal}), mémoire ou pile dépassée ?"
            ));
        }
        if !status.success() {
            return Err(format!(
                "sous-processus en échec (code {})",
                status.code().unwrap_or(-1)
            ));
        }
        decode_response(&output).ok_or_else(|| "réponse du sous-processus invalide".to_owned())
    }
}

fn fail(reason: &str) -> Extraction {
    Extraction::Failed {
        reason: reason.to_owned(),
    }
}

fn len64(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// Tue et récupère le processus, en signalant un échec de l'arrêt.
fn stop(child: &mut Child, reason: &str) -> String {
    match child.kill().and_then(|()| child.wait()) {
        Ok(_) => reason.to_owned(),
        Err(e) => format!("{reason} (arrêt impossible : {})", e.kind()),
    }
}

fn wait(child: &mut Child, deadline: Instant) -> Result<ExitStatus, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Ok(None) => return Err(stop(child, "délai dépassé, sous-processus arrêté")),
            Err(e) => return Err(stop(child, &format!("attente impossible : {}", e.kind()))),
        }
    }
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&len64(bytes.len()).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Coupe un indice trop long en gardant sa fin, où se trouve l'extension.
fn tail(s: &str) -> &str {
    let mut from = s.len().saturating_sub(MAX_HINT);
    while !s.is_char_boundary(from) {
        from += 1;
    }
    s.get(from..).unwrap_or_default()
}

fn encode_request(
    limits: &Limits,
    content: &[u8],
    content_type: &str,
    filename: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len().saturating_add(256));
    out.extend_from_slice(REQUEST);
    for value in [
        limits.max_input,
        limits.max_decompressed,
        u64::from(limits.max_depth),
        u64::from(limits.max_entries),
        len64(limits.max_text),
        u64::try_from(limits.max_duration.as_millis()).unwrap_or(u64::MAX),
        limits.max_memory,
    ] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    put(&mut out, tail(content_type).as_bytes());
    out.push(u8::from(filename.is_some()));
    put(&mut out, tail(filename.unwrap_or_default()).as_bytes());
    put(&mut out, content);
    out
}

fn read_u64(input: &mut impl Read) -> io::Result<u64> {
    let mut b = [0; 8];
    input.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// Champ précédé de sa longueur, refusé avant toute allocation s'il dépasse la borne.
fn read_field(input: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let len = read_u64(input)?;
    if len > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = Vec::new();
    input.take(len).read_to_end(&mut data)?;
    if len64(data.len()) != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(data)
}

fn limit(resource: Resource, value: u64) -> io::Result<()> {
    // Un plafond déjà plus bas posé par l'hôte ne peut pas être relevé : on le garde.
    let value = getrlimit(resource)
        .maximum
        .map_or(value, |cap| value.min(cap));
    let new = Rlimit {
        current: Some(value),
        maximum: Some(value),
    };
    Ok(setrlimit(resource, new)?)
}

fn serve(mut input: impl Read) -> io::Result<Extraction> {
    let mut magic = [0; 4];
    input.read_exact(&mut magic)?;
    if &magic != REQUEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut v = [0u64; 7];
    for value in &mut v {
        *value = read_u64(&mut input)?;
    }
    let [
        max_input,
        max_decompressed,
        depth,
        entries,
        text,
        millis,
        max_memory,
    ] = v;
    let limits = Limits {
        max_input,
        max_decompressed,
        max_depth: u32::try_from(depth).unwrap_or(u32::MAX),
        max_entries: u32::try_from(entries).unwrap_or(u32::MAX),
        max_text: usize::try_from(text).unwrap_or(usize::MAX),
        max_duration: Duration::from_millis(millis),
        max_memory,
    };
    // Avant de lire le contenu : la limite couvre tout ce qui suit. Pas de vidage mémoire, il
    // contiendrait la pièce jointe.
    limit(Resource::Core, 0)?;
    limit(Resource::As, max_memory)?;
    limit(
        Resource::Cpu,
        limits.max_duration.as_secs().saturating_add(10),
    )?;

    let content_type = read_field(&mut input, len64(MAX_HINT))?;
    let mut has_name = [0; 1];
    input.read_exact(&mut has_name)?;
    let name = read_field(&mut input, len64(MAX_HINT))?;
    let content = read_field(&mut input, max_input)?;
    let name = String::from_utf8_lossy(&name);
    Ok(extract(
        &content,
        &String::from_utf8_lossy(&content_type),
        (has_name == [1]).then_some(&*name),
        &limits,
    ))
}

/// Entrée du sous-processus. Le binaire l'appelle dès le début de `main`, avant tout le reste.
pub fn run_worker() -> ExitCode {
    // Le message d'une panique peut citer le document : on le tait.
    std::panic::set_hook(Box::new(|_| {}));
    // Quand la mémoire manque, le noyau choisit : cette pièce, pas le serveur qui la lit. Se désigner
    // est permis à tous. Un refus (`/proc` absent) ne change que ce choix, et n'a personne à qui le dire.
    std::fs::write("/proc/self/oom_score_adj", "1000").ok();
    let Ok(result) = serve(io::stdin().lock()) else {
        return ExitCode::from(2);
    };
    let body = encode_response(&result);
    let mut out = io::stdout().lock();
    let written = out
        .write_all(RESPONSE)
        .and_then(|()| out.write_all(&len64(body.len()).to_le_bytes()))
        .and_then(|()| out.write_all(&body))
        .and_then(|()| out.flush());
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(3),
    }
}

fn encode_response(result: &Extraction) -> Vec<u8> {
    let mut out = Vec::new();
    match result {
        Extraction::Text {
            text,
            truncated,
            skipped,
        } => {
            out.push(0);
            out.push(u8::from(*truncated));
            put(&mut out, text.as_bytes());
            for item in skipped {
                let (code, detail) = match &item.reason {
                    SkipReason::Encrypted => (0, ""),
                    SkipReason::Unsupported(d) => (1, d.as_str()),
                    SkipReason::Failed(d) => (2, d.as_str()),
                    SkipReason::Limit(d) => (3, d.as_str()),
                };
                out.push(code);
                put(&mut out, tail(&item.path).as_bytes());
                put(&mut out, detail.as_bytes());
            }
        }
        Extraction::NoText => out.push(1),
        Extraction::Encrypted => out.push(2),
        Extraction::Unsupported { detected } => {
            out.push(3);
            put(&mut out, detected.as_bytes());
        }
        Extraction::Failed { reason } => {
            out.push(4);
            put(&mut out, reason.as_bytes());
        }
    }
    out
}

/// La magie est cherchée : ce qu'une bibliothèque aurait écrit avant elle est ignoré.
fn decode_response(output: &[u8]) -> Option<Extraction> {
    let start = output.windows(4).position(|w| w == RESPONSE)?;
    let mut input = output.get(start + 4..)?;
    let body = read_field(&mut input, len64(output.len())).ok()?;
    let mut body = body.as_slice();
    let string = |body: &mut &[u8]| -> Option<String> {
        let max = len64(body.len());
        String::from_utf8(read_field(body, max).ok()?).ok()
    };
    let byte = |body: &mut &[u8]| -> Option<u8> {
        let (&b, rest) = body.split_first()?;
        *body = rest;
        Some(b)
    };
    Some(match byte(&mut body)? {
        0 => {
            let truncated = byte(&mut body)? != 0;
            let text = string(&mut body)?;
            let mut skipped = Vec::new();
            while !body.is_empty() {
                let code = byte(&mut body)?;
                let path = string(&mut body)?;
                let detail = string(&mut body)?;
                let reason = match code {
                    0 => SkipReason::Encrypted,
                    1 => SkipReason::Unsupported(detail),
                    2 => SkipReason::Failed(detail),
                    3 => SkipReason::Limit(detail),
                    _ => return None,
                };
                skipped.push(Skipped { path, reason });
            }
            Extraction::Text {
                text,
                truncated,
                skipped,
            }
        }
        1 => Extraction::NoText,
        2 => Extraction::Encrypted,
        3 => Extraction::Unsupported {
            detected: string(&mut body)?,
        },
        4 => Extraction::Failed {
            reason: string(&mut body)?,
        },
        _ => return None,
    })
}
