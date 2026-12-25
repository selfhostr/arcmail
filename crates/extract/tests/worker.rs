//! Sous-processus d'extraction. Sans harnais : ce binaire est aussi le sous-processus.
#![allow(clippy::unwrap_used)]

mod common;

use arcmail_extract::{
    ExtractWorker, Extraction, Limits, SkipReason, WORKER_ARG, extract, run_worker,
};
use common::*;
use std::process::ExitCode;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some_and(|a| a == WORKER_ARG) {
        return run_worker();
    }
    let tests: [(&str, fn()); 7] = [
        ("the_kernel_takes_it_first", the_kernel_takes_it_first),
        ("same_results_as_in_process", same_results_as_in_process),
        ("killed_child_is_failed", killed_child_is_failed),
        (
            "blocked_child_is_stopped_in_time",
            blocked_child_is_stopped_in_time,
        ),
        ("memory_hog_is_failed", memory_hog_is_failed),
        ("bad_answers_are_failed", bad_answers_are_failed),
        (
            "limits_are_checked_before_spawning",
            limits_are_checked_before_spawning,
        ),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
    ExitCode::SUCCESS
}

/// Dans un conteneur à court de mémoire, le noyau doit tuer l'extraction, pas le serveur.
fn the_kernel_takes_it_first() {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg(WORKER_ARG)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let path = format!("/proc/{}/oom_score_adj", child.id());
    let started = Instant::now();
    let read = || std::fs::read_to_string(&path).unwrap();
    while read().trim() != "1000" && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let score = read();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(score.trim(), "1000");
}

fn shell(script: &str, limits: Limits) -> ExtractWorker {
    ExtractWorker::with_command("/bin/sh".into(), vec!["-c".into(), script.into()], limits)
}

fn reason(result: Extraction) -> String {
    match result {
        Extraction::Failed { reason } => reason,
        other => panic!("Failed attendu : {other:?}"),
    }
}

fn same_results_as_in_process() {
    let limits = Limits::default();
    let worker = ExtractWorker::new(limits).unwrap();
    let mut cases = samples();
    cases.push(("secret.pdf", encrypted_pdf("x")));
    cases.push(("secret.zip", mark_encrypted(zip_of(&[("é.txt", b"x")]))));
    cases.push(("image.bin", vec![0, 1, 0, 2]));
    cases.push(("a.gz", vec![0x1F, 0x8B, 0, 0]));
    cases.push(("a.docx", vec![0, 1, 0, 2]));
    for (name, content) in cases {
        assert_eq!(
            worker.extract(&content, "", Some(name)),
            extract(&content, "", Some(name), &limits),
            "{name}"
        );
    }
}

fn killed_child_is_failed() {
    let worker = shell("kill -9 $$", Limits::default());
    // Contenu plus grand qu'un tube : l'écriture échoue sans bloquer.
    let why = reason(worker.extract(&vec![b'a'; 4 << 20], "", None));
    assert!(why.contains("signal 9"), "{why}");
    let why = reason(shell("exit 7", Limits::default()).extract(b"a", "", None));
    assert!(why.contains("code 7"), "{why}");
}

fn blocked_child_is_stopped_in_time() {
    let limits = Limits {
        max_duration: Duration::from_millis(200),
        ..Limits::default()
    };
    // `sleep` survit à son shell et garde les tubes : l'appelant ne doit pas l'attendre.
    for script in ["sleep 8", "exec sleep 8", "exec >&-; exec sleep 8"] {
        let start = Instant::now();
        let worker = shell(script, limits).grace(Duration::from_millis(100));
        let why = reason(worker.extract(&vec![b'a'; 1 << 20], "", None));
        assert!(why.contains("délai"), "{script} : {why}");
        assert!(start.elapsed() < Duration::from_secs(3), "{script}");
    }
}

fn memory_hog_is_failed() {
    let limits = Limits {
        max_memory: 96 << 20,
        ..Limits::default()
    };
    let big = vec![b'a'; 200 << 20];
    let bomb = zip_of(&[("a.txt", &big)]);
    // Selon l'allocation qui échoue, le refus est rattrapé (limite notée) ou le processus meurt.
    match ExtractWorker::new(limits).unwrap().extract(&bomb, "", None) {
        Extraction::Failed { reason } => assert!(reason.contains("signal"), "{reason}"),
        Extraction::Text { skipped, .. } => {
            assert_eq!(skipped[0].reason, SkipReason::Limit("mémoire".into()));
        }
        other => panic!("{other:?}"),
    }
}

fn bad_answers_are_failed() {
    for script in [
        "echo nimporte quoi",
        "printf 'AXR1\\377\\377\\377\\377'",
        "true",
    ] {
        let why = reason(shell(script, Limits::default()).extract(b"a", "", None));
        assert!(why.contains("invalide"), "{script} : {why}");
    }
    let missing = ExtractWorker::with_command("/inexistant".into(), Vec::new(), Limits::default());
    assert!(reason(missing.extract(b"a", "", None)).contains("lancer"));
}

fn limits_are_checked_before_spawning() {
    let limits = Limits {
        max_input: 2,
        ..Limits::default()
    };
    let missing = ExtractWorker::with_command("/inexistant".into(), Vec::new(), limits);
    assert!(reason(missing.extract(b"abc", "", None)).starts_with("limite"));
}
