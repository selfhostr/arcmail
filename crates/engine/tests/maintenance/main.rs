//! Entretien : compaction, recompression, contrôle, sceau, sauvegarde. Mêmes outils que les tests
//! du moteur.

#![allow(clippy::unwrap_used)]

mod backup;
#[path = "../engine/builder.rs"]
#[allow(dead_code)]
mod builder;
#[path = "../engine/common.rs"]
#[allow(dead_code)]
mod common;
mod compaction;
mod concurrent;
mod copies;
mod crash;
mod expiry;
mod folder;
mod foreign;
mod helpers;
mod index;
mod loss;
mod model;
mod recompression;
mod refused;
mod repair;
mod safety;
mod schedule;
mod scrub;
mod sealing;
mod verdict;
