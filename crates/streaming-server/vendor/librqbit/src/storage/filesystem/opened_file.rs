use std::fs::File;

use parking_lot::RwLock;

#[derive(Debug)]
pub(crate) struct OpenedFile {
    pub file: RwLock<Option<File>>,
    /// RILLIO (vendor/README-RILLIO.md, Change 5): whether this handle has
    /// been marked sparse already (tried once per handle, success or not).
    #[cfg(windows)]
    tried_marking_sparse: std::sync::atomic::AtomicBool,
}

impl OpenedFile {
    pub fn new(f: File) -> Self {
        Self::from_option(Some(f))
    }

    pub fn new_dummy() -> Self {
        Self::from_option(None)
    }

    fn from_option(f: Option<File>) -> Self {
        Self {
            file: RwLock::new(f),
            #[cfg(windows)]
            tried_marking_sparse: Default::default(),
        }
    }

    pub fn take(&self) -> anyhow::Result<Option<File>> {
        let mut f = self.file.write();
        Ok(f.take())
    }

    pub fn take_clone(&self) -> anyhow::Result<Self> {
        let f = self.take()?;
        Ok(Self::from_option(f))
    }

    /// RILLIO (vendor/README-RILLIO.md, Change 5; upstream bd62a3213ddc and
    /// ced42663a422): mark the file sparse before it is sized or written, so
    /// NTFS does not zero-fill everything below the first far write. Once per
    /// handle. A file from an older version (sized without the flag) is
    /// converted on its first write here: measured, that keeps its data and
    /// still skips the zero-fill. A filesystem without sparse files (FAT32,
    /// exFAT) refuses; that file then behaves exactly as before, logged once.
    ///
    /// The marking happens under the file's WRITE lock and the flag is set
    /// only after it: every size or write takes the lock too, so none can run
    /// between another thread claiming the flag and the file being sparse
    /// (setting the flag first let a second writer skip ahead of the mark).
    #[cfg(windows)]
    pub fn mark_sparse_once(&self) {
        use std::sync::atomic::Ordering;
        if self.tried_marking_sparse.load(Ordering::Acquire) {
            return;
        }
        let g = self.file.write();
        if self.tried_marking_sparse.load(Ordering::Acquire) {
            return;
        }
        if let Some(f) = g.as_ref() {
            if let Err(e) = super::sparse::mark_file_sparse(f) {
                tracing::warn!(
                    "could not mark a data file sparse ({e}); a write far into it will \
                     zero-fill the file up to that point first"
                );
            }
        }
        self.tried_marking_sparse.store(true, Ordering::Release);
    }
}
