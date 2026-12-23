//! Import d'un arbre de fichiers `.eml` ; les fichiers `.mbox` qu'il contient sont lus aussi.

use crate::{
    headers,
    import::{
        self, CancelFlag, Emitter, Found, ImportError, ImportOptions, ImportReport, Progress,
        ResumePoint, Stop,
    },
    mailstore, manifest, mbox,
    walk::{self, Dir},
};
use arcmail_core::{ArchiveId, IngestSink};
use std::{cmp::Ordering, path::Path};

pub async fn import_eml_tree<S: IngestSink>(
    root: &Path,
    archive: ArchiveId,
    options: &ImportOptions,
    sink: &S,
    cancel: &CancelFlag,
    progress: Progress<'_>,
) -> Result<ImportReport, ImportError> {
    let root = walk::root_dir(root)?;
    let owned = options.clone();
    let mailstore = root.join(mailstore::MAILSTORE_MARKER).is_file();
    import::run(archive, options, sink, cancel, progress, move |out| {
        let tree = mbox::Tree {
            mapped: manifest::folder_map(&root, out)?.unwrap_or_default(),
            options: owned,
        };
        let top = Dir {
            path: root,
            rel: Vec::new(),
            folder: Vec::new(),
        };
        visit(&tree, &top, mailstore, out)
    })
    .await
}

/// Dossier d'archive d'un sous-dossier : celui du manifeste, sinon son nom, sans le `.sbd` de
/// Thunderbird.
fn sub_folder(
    tree: &mbox::Tree,
    dir: &Dir,
    bytes: &[u8],
    out: &Emitter,
) -> Result<Vec<String>, Stop> {
    let mapped = |name: &[u8]| tree.mapped.get(&walk::encode_rel(&dir.rel, Some(name)));
    let base = bytes.strip_suffix(b".sbd").unwrap_or(bytes);
    if let Some(folder) = mapped(bytes).or_else(|| mapped(base)) {
        return Ok(folder.clone());
    }
    let mut folder = dir.folder.clone();
    folder.push(walk::folder_name(dir, base, out)?);
    Ok(folder)
}

fn visit(tree: &mbox::Tree, dir: &Dir, mailstore: bool, out: &Emitter) -> Result<(), Stop> {
    let listing = walk::list(dir, out)?;
    for file in &listing.files {
        let name = file.name.as_encoded_bytes();
        let path = walk::encode_rel(&dir.rel, Some(name));
        if dir.rel.is_empty()
            && (name == manifest::MANIFEST_NAME.as_bytes()
                || (mailstore && name == mailstore::MAILSTORE_MARKER.as_bytes()))
        {
            continue;
        }
        let wanted = file.path.extension().is_some_and(|ext| {
            tree.options
                .eml_extensions
                .iter()
                .any(|w| ext.eq_ignore_ascii_case(w.as_str()))
        });
        if !wanted && mbox::is_mbox_name(name) {
            let folder = tree.folder_of(dir, name, out)?;
            tree.file(&file.path, &dir.rel, name, &folder, out)?;
            continue;
        }
        if !wanted {
            out.ignored(&path, "pas un fichier mail")?;
            continue;
        }
        if tree
            .options
            .resume
            .as_ref()
            .is_some_and(|r| walk::compare_resume(&dir.rel, name, r) != Ordering::Greater)
        {
            out.send(import::Event::Skipped)?;
            continue;
        }
        match walk::read_file(&file.path, tree.options.max_message_bytes) {
            Err(e) => out.failure(&path, e)?,
            Ok((raw, _)) if raw.is_empty() => out.failure(&path, "fichier vide")?,
            Ok((raw, mtime)) => {
                let internal_date = headers::received_date(&raw)
                    .or_else(|| mailstore.then(|| mailstore::date(&raw)).flatten())
                    .or(mtime.filter(|_| tree.options.use_file_mtime));
                out.message(Found {
                    folder: walk::folder_path(&tree.options, &dir.folder, "Import"),
                    raw,
                    reference: path.clone(),
                    internal_date,
                    flags: Vec::new(),
                    point: ResumePoint { path, offset: 0 },
                })?;
            }
        }
    }
    for entry in &listing.dirs {
        let bytes = entry.name.as_encoded_bytes();
        let path = walk::encode_rel(&dir.rel, Some(bytes));
        if dir.rel.len() >= walk::MAX_DEPTH {
            out.failure(&path, "arborescence trop profonde")?;
            continue;
        }
        let folder = sub_folder(tree, dir, bytes, out)?;
        visit(tree, &walk::child(dir, entry, folder), mailstore, out)?;
    }
    Ok(())
}
