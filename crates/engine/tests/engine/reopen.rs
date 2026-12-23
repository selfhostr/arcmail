//! Un moteur fermé a tout lâché : un autre peut ouvrir le même dossier aussitôt.

use crate::common::*;

fn one(n: usize) -> Vec<u8> {
    mail(n, "suite", vec![])
}

#[test]
fn closing_and_reopening_never_finds_a_lock_left_behind() {
    let w = while_launching(|| {
        let mut w = World::new();
        for n in 0..60 {
            w.put_one(&one(n));
            w.drain();
            if n % 2 == 0 {
                run(w.engine.shutdown());
            }
            w = w.reopen();
        }
        w
    });
    w.check();
    assert_eq!(w.contents()[&w.archive].len(), 60);
}
