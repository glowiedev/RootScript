//! Loads the IDLs of each `idls` directory once and reuses them until the
//! directory changes.
//!
//! Whether a directory changed is decided by a fingerprint of its JSON files
//! (name, size and modification time), which costs one directory listing
//! and a `stat` per file instead of reading and parsing every IDL. The
//! server also drops the whole cache when the client reports a change to an
//! `idls/*.json` file, which covers edits the fingerprint cannot see (same
//! size within the file system's timestamp resolution).

use std::collections::HashMap;
use std::ffi::OsString;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use rootscript::{find_idls_dir, Diagnostic, IdlRegistry};

/// The programs of one `idls` directory, and the problems loading it.
#[derive(Debug, Default)]
pub struct Idls {
    pub registry: IdlRegistry,
    pub diagnostics: Vec<Diagnostic>,
}

type Fingerprint = Option<Vec<(OsString, u64, Option<SystemTime>)>>;

struct Entry {
    fingerprint: Fingerprint,
    idls: Arc<Idls>,
}

#[derive(Default)]
pub struct IdlCache {
    entries: HashMap<PathBuf, Entry>,
    empty: Arc<Idls>,
    /// How many times a directory was actually read. For tests and logs.
    pub loads: usize,
}

impl IdlCache {
    /// The IDLs for a source file: those of the nearest `idls` directory,
    /// or none for documents that are not files on disk.
    pub fn for_source(&mut self, path: Option<&Path>) -> Arc<Idls> {
        match path.and_then(find_idls_dir) {
            Some(dir) => self.load(&dir),
            None => self.empty.clone(),
        }
    }

    pub fn load(&mut self, dir: &Path) -> Arc<Idls> {
        let fingerprint = fingerprint(dir);
        if let Some(entry) = self.entries.get(dir) {
            if entry.fingerprint == fingerprint {
                return entry.idls.clone();
            }
        }
        self.loads += 1;
        debug!("loading IDLs from {}", dir.display());
        let (registry, diagnostics) = match catch_unwind(AssertUnwindSafe(|| IdlRegistry::load_dir(dir))) {
            Ok(loaded) => loaded,
            Err(_) => {
                log!("internal error: loading the IDLs in {} panicked", dir.display());
                let message = "internal error: the IDLs in this directory could not be loaded (the loader crashed)";
                (IdlRegistry::empty(), vec![Diagnostic::file(rootscript::Severity::Error, dir, message)])
            }
        };
        let idls = Arc::new(Idls { registry, diagnostics });
        self.entries.insert(dir.to_path_buf(), Entry { fingerprint, idls: idls.clone() });
        idls
    }

    /// Forgets every directory, so the next use re-reads it.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Name, size and modification time of every `*.json` file directly in
/// `dir` (the files `IdlRegistry::load_dir` reads), sorted by name. `None`
/// when the directory cannot be listed.
fn fingerprint(dir: &Path) -> Fingerprint {
    let mut files: Vec<(OsString, u64, Option<SystemTime>)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")))
        .filter_map(|entry| {
            // `metadata` follows symlinks, as `load_dir`'s `is_file` does.
            let metadata = std::fs::metadata(entry.path()).ok()?;
            metadata.is_file().then(|| (entry.file_name(), metadata.len(), metadata.modified().ok()))
        })
        .collect();
    files.sort();
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{temp_dir, MEMO_IDL as MEMO};

    #[test]
    fn reuses_a_directory_until_it_changes() {
        let root = temp_dir("cache");
        let idls = root.join("idls");
        std::fs::create_dir(&idls).unwrap();
        std::fs::write(idls.join("memo.json"), MEMO).unwrap();
        let source = root.join("main.rootscript");

        let mut cache = IdlCache::default();
        let first = cache.for_source(Some(&source));
        assert_eq!(first.registry.programs().len(), 1);
        assert!(first.diagnostics.is_empty());
        let second = cache.for_source(Some(&source));
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.loads, 1);

        // A new file changes the fingerprint.
        std::fs::write(idls.join("broken.json"), "{").unwrap();
        let third = cache.for_source(Some(&source));
        assert_eq!(cache.loads, 2);
        assert_eq!(third.diagnostics.len(), 1);
        assert!(third.diagnostics[0].is_error());

        // So does a change in size; files that are not JSON do not matter.
        std::fs::write(idls.join("broken.json"), "{}").unwrap();
        std::fs::write(idls.join("notes.txt"), "hello").unwrap();
        let fourth = cache.for_source(Some(&source));
        assert_eq!(cache.loads, 3);
        assert_eq!(fourth.diagnostics.len(), 1);
        assert!(!fourth.diagnostics[0].is_error());
        let _ = cache.for_source(Some(&source));
        assert_eq!(cache.loads, 3);

        cache.clear();
        let _ = cache.for_source(Some(&source));
        assert_eq!(cache.loads, 4);

        // Documents that are not files get no IDLs at all.
        assert!(cache.for_source(None).registry.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn survives_an_idl_that_crashes_the_loader() {
        // At the time of writing, the Codama loader computes `discriminator + 1`
        // for the next enum variant, which overflows (and panics in debug
        // builds) after a variant whose discriminator is `u64::MAX`.
        let idl = MEMO.replace(
            r#""definedTypes": [],"#,
            r#""definedTypes": [{"kind":"definedTypeNode","name":"e","type":{"kind":"enumTypeNode","variants":[
                {"kind":"enumEmptyVariantTypeNode","name":"a","discriminator":18446744073709551615},{"kind":"enumEmptyVariantTypeNode","name":"b"}]}}],"#,
        );
        assert_ne!(idl, MEMO, "the fixture no longer has the text this test edits");
        let root = temp_dir("crash");
        std::fs::create_dir(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/odd.json"), idl).unwrap();
        let mut cache = IdlCache::default();
        // Whether the loader copes or crashes, the cache returns normally.
        let idls = cache.for_source(Some(&root.join("main.rootscript")));
        assert!(idls.registry.programs().len() == 1 || idls.diagnostics.iter().any(|d| d.message.starts_with("internal error")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
