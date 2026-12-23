//! The chart decryptor, with a disk cache for free charts only.
//!
//! o-charts cells go through `oexserverd` on every start and stay in
//! memory; converted free S-57 cells are cached. See [`crate::cache`].

use std::path::Path;

use crate::cache::SencCache;
use crate::decrypt::{ChartDecryptor, DecryptResult};

/// Chart decryptor: o-charts cells decrypted into memory, free S-57 cells
/// converted once and cached on disk.
pub struct CachedDecryptor {
    /// `None` when the o-charts helper could not be started — free S-57
    /// charts still load; only encrypted cells are refused.
    decryptor: Option<ChartDecryptor>,
    cache: SencCache,
    cache_enabled: bool,
}

impl CachedDecryptor {
    /// Create a new cached decryptor.
    ///
    /// Falls back to uncached if cache directory creation fails.
    pub fn new(decryptor: ChartDecryptor) -> Self {
        let (cache, cache_enabled) = match SencCache::new() {
            Ok(c) => (c, true),
            Err(e) => {
                log::warn!("Disk cache unavailable: {}. Running uncached.", e);
                // Create a dummy cache that won't be used
                (SencCache::with_dir(std::env::temp_dir().join("manx_dummy_cache"))
                    .unwrap_or_else(|_| panic!("Failed to create even temp cache")),
                 false)
            }
        };

        Self {
            decryptor: Some(decryptor),
            cache,
            cache_enabled,
        }
    }

    /// A decryptor for a chart folder: the o-charts helper if it starts,
    /// and S-57 conversion either way. A machine that cannot run the helper
    /// (no licence, no Rosetta on an Apple-silicon Mac) still reads free
    /// ENCs rather than refusing the whole folder.
    pub fn open(fpr_path: &str) -> Self {
        match ChartDecryptor::new(fpr_path) {
            Ok(d) => Self::new(d),
            Err(e) => {
                log::warn!("o-charts decryption unavailable ({e}); S-57 charts only");
                let mut s = Self::uncached_placeholder();
                if let Ok(cache) = SencCache::new() {
                    s.cache = cache;
                    s.cache_enabled = true;
                }
                s
            }
        }
    }

    /// No o-charts helper, and a cache in `dir`: what a test of S-57
    /// loading needs, without reading or filling the real `~/.cache/manx`
    /// — where an earlier run's cached cell would answer instead of the
    /// converter under test.
    #[cfg(test)]
    pub(crate) fn s57_only_in(dir: std::path::PathBuf) -> Self {
        Self {
            decryptor: None,
            cache: SencCache::with_dir(dir).expect("a test cache folder"),
            cache_enabled: true,
        }
    }

    fn uncached_placeholder() -> Self {
        Self {
            decryptor: None,
            cache: SencCache::with_dir(std::env::temp_dir().join("manx_dummy"))
                .expect("temp dir should exist"),
            cache_enabled: false,
        }
    }

    /// An unencrypted S-57 cell (`.000`, updates beside it) as SENC bytes,
    /// converted once and cached. The cache key covers the size and date of
    /// the base file and every update, so a new update is picked up.
    pub fn s57_senc(&self, path: &Path) -> Result<Vec<u8>, String> {
        use std::hash::{Hash, Hasher};
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("cell");
        let mut h = std::collections::hash_map::DefaultHasher::new();
        crate::s57::ENCODER_VERSION.hash(&mut h);
        let updates = crate::s57::cell::update_files(path);
        for p in std::iter::once(path).chain(updates.iter().map(|(_, p)| p.as_path())) {
            let Ok(meta) = std::fs::metadata(p) else { continue };
            meta.len().hash(&mut h);
            if let Ok(t) = meta.modified() {
                t.hash(&mut h);
            }
        }
        let contents = h.finish();
        // Named for where the cell is as well as what is in it, so that the
        // conversion of an earlier edition can be told from that of another
        // copy of the cell in another folder, and removed.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut h);
        let cell_name = format!("{}{stem}_", crate::cache::FREE_PREFIX);
        let of_this_cell = format!("{cell_name}{:016x}_", h.finish());
        let key = format!("{of_this_cell}{contents:016x}");
        // Up to 0.6.1 the name had no place in it.
        let old_key = format!("{cell_name}{contents:016x}");
        if self.cache_enabled {
            for name in [&key, &old_key] {
                match self.cache.read_cached(name) {
                    Ok(cached) if is_whole(&cached) => return Ok(cached),
                    // Cut short by a power failure: convert it again.
                    Ok(_) => log::warn!("The cached {stem} is damaged; converting it again"),
                    Err(_) => {}
                }
            }
        }
        let bytes = crate::guard::caught(stem, || {
            crate::s57::cell::Cell::open(path)
                .map(|cell| crate::s57::senc_encode::encode(&cell))
                .map_err(|e| e.to_string())
        })??;
        if self.cache_enabled {
            if let Err(e) = self.cache.write_cache(&key, &bytes) {
                log::warn!("Failed to cache {stem}: {e}");
            } else {
                self.cache.remove_where(|name| {
                    let old_style = name.strip_prefix(&cell_name).is_some_and(|rest| {
                        rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_hexdigit())
                    });
                    name != key && (name.starts_with(&of_this_cell) || old_style)
                });
            }
        }
        Ok(bytes)
    }

    /// Create with cache disabled (for testing or when disk access is slow).
    pub fn uncached(decryptor: ChartDecryptor) -> Self {
        Self {
            decryptor: Some(decryptor),
            cache: SencCache::with_dir(std::env::temp_dir().join("manx_dummy"))
                .expect("temp dir should exist"),
            cache_enabled: false,
        }
    }

    /// Decrypt an o-charts cell into memory.
    ///
    /// Never read from or written to disk: the licences forbid storing the
    /// decrypted data, so each start asks `oexserverd` again.
    pub fn decrypt_chart<P: AsRef<Path>>(
        &mut self,
        chart_path: P,
        install_key: &str,
    ) -> DecryptResult<Vec<u8>> {
        let Some(decryptor) = self.decryptor.as_mut() else {
            return Err(crate::decrypt::DecryptError::BinaryNotFound(Vec::new()));
        };
        // o-charts' conditions: the agreement that comes with the chart set
        // is accepted before the charts are used. Every decryption comes
        // through here, the command-line tools included.
        crate::shop::eula::check(chart_path.as_ref())
            .map_err(crate::decrypt::DecryptError::EulaNotAccepted)?;
        decryptor.decrypt_chart(chart_path.as_ref(), install_key)
    }

    /// Get cache statistics.
    pub fn cache_stats(&self) -> crate::cache::CacheStats {
        self.cache.stats()
    }

    /// Check if caching is enabled.
    pub fn is_cache_enabled(&self) -> bool {
        self.cache_enabled
    }

    /// Access the underlying decryptor (for restart, etc.)
    pub fn decryptor_mut(&mut self) -> Option<&mut ChartDecryptor> {
        self.decryptor.as_mut()
    }

    /// Clear the disk cache.
    pub fn clear_cache(&self) -> std::io::Result<()> {
        self.cache.clear()
    }
}

/// Whether a cached SENC is all there: records, each with its length, that
/// end exactly where the file does, the last being the empty end record.
fn is_whole(senc: &[u8]) -> bool {
    let mut rest = senc;
    while let Some(len) = rest.get(2..6) {
        let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
        if rest == [0; 6] && rest.len() < senc.len() {
            return true;
        }
        if len < 6 || len > rest.len() {
            return false;
        }
        rest = &rest[len..];
    }
    rest.is_empty() && !senc.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Full integration tests require oexserverd and chart files; these
    // cover the wrapper's own logic with no helper at all.

    fn without_helper(dir: &Path) -> CachedDecryptor {
        CachedDecryptor {
            decryptor: None,
            cache: SencCache::with_dir(dir.to_path_buf()).unwrap(),
            cache_enabled: true,
        }
    }

    /// o-charts' conditions: no unencrypted chart data on any medium. A
    /// decrypted cell sitting in the cache folder (as versions up to 0.5.1
    /// left them) is not served; without the helper the cell is refused.
    #[test]
    fn a_licensed_cell_is_never_served_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = without_helper(dir.path());
        d.cache.write_cache("DK4KATKS", b"senc bytes").unwrap();
        assert!(matches!(
            d.decrypt_chart("/charts/DK4KATKS.oesu", "key"),
            Err(crate::decrypt::DecryptError::BinaryNotFound(_))
        ));
    }

    /// An S-57 cell is converted once and then read from the cache; a new
    /// update file beside it changes the key, so the update is not hidden
    /// behind the stale conversion.
    #[test]
    fn a_new_s57_update_is_not_hidden_by_the_cache() {
        let fixtures = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/s57"));
        let cells = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let d = without_helper(cache_dir.path());
        let cell = cells.path().join("US4MA1BD.000");
        std::fs::copy(fixtures.join("US4MA1BD.000"), &cell).unwrap();

        let base = d.s57_senc(&cell).unwrap();
        assert_eq!(d.cache_stats().file_count, 1);
        std::fs::copy(fixtures.join("US4MA1BD.001"), cells.path().join("US4MA1BD.001")).unwrap();
        let updated = d.s57_senc(&cell).unwrap();
        assert_ne!(base, updated, "the update was not applied");
        assert_eq!(d.cache_stats().file_count, 1, "the conversion it replaces is gone");

        // And a repeat is answered from the cache, not converted again.
        let only_cached = || std::fs::read_dir(cache_dir.path()).unwrap().next().unwrap().unwrap().path();
        const FROM_THE_CACHE: [u8; 8] = [1, 0, 8, 0, 0, 0, 7, 7];
        std::fs::write(only_cached(), FROM_THE_CACHE).unwrap();
        assert_eq!(d.s57_senc(&cell).unwrap(), FROM_THE_CACHE);

        // A real conversion passes for whole.
        assert!(is_whole(&base) && is_whole(&updated));

        // Unless a power cut left it empty, zeroed or short.
        for damaged in [&b""[..], &[0; 4096], &updated[..updated.len() - 3]] {
            std::fs::write(only_cached(), damaged).unwrap();
            assert_eq!(d.s57_senc(&cell).unwrap(), updated);
            assert_eq!(std::fs::read(only_cached()).unwrap(), updated, "repaired");
        }

        // Another copy of the cell elsewhere keeps its own conversion.
        let elsewhere = tempfile::tempdir().unwrap();
        let copy = elsewhere.path().join("US4MA1BD.000");
        std::fs::copy(&cell, &copy).unwrap();
        d.s57_senc(&copy).unwrap();
        assert_eq!(d.cache_stats().file_count, 2);
    }

    /// A base re-issued with updates 1 to 5 in it is followed by `.006`:
    /// found without the five before it, in order, and part of the key.
    #[test]
    fn updates_need_not_start_at_one() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["US4MA1BD.000", "US4MA1BD.007", "US4MA1BD.006", "US4MA1BD.TXT", "US5XX.001"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let found = crate::s57::cell::update_files(&dir.path().join("US4MA1BD.000"));
        assert_eq!(found.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [6, 7]);

        // The fixture's .001, renamed as the producer never would, is still
        // tried: the number inside the file is what decides.
        let fixtures = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/s57"));
        std::fs::copy(fixtures.join("US4MA1BD.000"), dir.path().join("US4MA1BD.000")).unwrap();
        std::fs::remove_file(dir.path().join("US4MA1BD.007")).unwrap();
        std::fs::copy(fixtures.join("US4MA1BD.001"), dir.path().join("US4MA1BD.006")).unwrap();
        let cell = crate::s57::cell::Cell::open(&dir.path().join("US4MA1BD.000")).unwrap();
        assert_eq!(cell.updates_applied, 1);
    }
}
