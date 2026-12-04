use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
};

use anyhow::Context;
use tracing::warn;

use crate::{
    storage::StorageFactoryExt,
    torrent_state::{ManagedTorrentShared, TorrentMetadata},
};

use crate::storage::{StorageFactory, TorrentStorage};

use super::opened_file::OpenedFile;

/// RILLIO (vendor/README-RILLIO.md, Change 4; upstream f39a27a2252b "fix
/// windows pread_exact (#625)"): `seek_read` may return fewer bytes than
/// asked, and 0 at end of file. The published 8.1.1 called it once and
/// ignored the count, so a short or empty file "read" successfully with the
/// buffer left as it was. The initial check then SHA1-hashed the whole
/// torrent over a 0-byte fresh file instead of skipping it, and a piece
/// identical to the previous one verified with nothing on disk. Loop until
/// full; 0 bytes is EOF, an error, as `read_exact_at` is on unix.
#[cfg(target_family = "windows")]
pub(crate) fn pread_exact_windows(
    f: &std::fs::File,
    mut offset: u64,
    mut buf: &mut [u8],
) -> anyhow::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof").into());
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// The storage layer's positional read on one open file, the same call
/// `FilesystemStorage::pread_exact` makes. Exposed (hidden) so
/// `crates/streaming-server/tests` can pin its contract: a read that cannot
/// fill the buffer is an error on every platform.
#[doc(hidden)]
pub fn rillio_pread_exact(f: &std::fs::File, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
    #[cfg(target_family = "windows")]
    {
        pread_exact_windows(f, offset, buf)
    }
    #[cfg(target_family = "unix")]
    {
        use std::os::unix::fs::FileExt;
        Ok(f.read_exact_at(buf, offset)?)
    }
}

/// RILLIO (vendor/README-RILLIO.md, Change 4; upstream 9.1.0's Windows
/// `pwrite_all`): write all of `buf` at `offset` through a positional write
/// that may write less than asked (`seek_write` may). The published 8.1.1
/// loop subtracted the count but wrote the SAME buffer at the SAME offset
/// again, so a short write repeated the buffer's head over itself and left
/// its tail unwritten. Advance both; 0 bytes written is an error, as
/// `write_all_at` makes it on unix. Hidden-public so
/// `crates/streaming-server/tests` can drive it with a writer that writes
/// short on purpose.
#[doc(hidden)]
#[allow(unused)]
pub fn rillio_pwrite_all_with(
    mut offset: u64,
    mut buf: &[u8],
    mut write_at: impl FnMut(&[u8], u64) -> std::io::Result<usize>,
) -> anyhow::Result<()> {
    while !buf.is_empty() {
        let n = write_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "wrote 0 bytes").into());
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

#[derive(Default, Clone, Copy)]
pub struct FilesystemStorageFactory {}

impl StorageFactory for FilesystemStorageFactory {
    type Storage = FilesystemStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<FilesystemStorage> {
        Ok(FilesystemStorage {
            output_folder: shared.options.output_folder.clone(),
            opened_files: Default::default(),
        })
    }

    fn clone_box(&self) -> crate::storage::BoxStorageFactory {
        self.boxed()
    }
}

pub struct FilesystemStorage {
    pub(super) output_folder: PathBuf,
    pub(super) opened_files: Vec<OpenedFile>,
}

impl FilesystemStorage {
    pub(super) fn take_fs(&self) -> anyhow::Result<Self> {
        Ok(Self {
            opened_files: self
                .opened_files
                .iter()
                .map(|f| f.take_clone())
                .collect::<anyhow::Result<Vec<_>>>()?,
            output_folder: self.output_folder.clone(),
        })
    }
}

impl TorrentStorage for FilesystemStorage {
    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let of = self.opened_files.get(file_id).context("no such file")?;
        #[cfg(target_family = "unix")]
        {
            use std::os::unix::fs::FileExt;
            Ok(of
                .file
                .read()
                .as_ref()
                .context("file is None")?
                .read_exact_at(buf, offset)?)
        }
        #[cfg(target_family = "windows")]
        {
            let g = of.file.read();
            let f = g.as_ref().context("file is None")?;
            pread_exact_windows(f, offset, buf)
        }
        #[cfg(not(any(target_family = "unix", target_family = "windows")))]
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut g = of.file.write();
            let mut f = g.as_ref().context("file is None")?;
            f.seek(SeekFrom::Start(offset))?;
            Ok(f.read_exact(buf)?)
        }
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let of = self.opened_files.get(file_id).context("no such file")?;
        #[cfg(target_family = "unix")]
        {
            use std::os::unix::fs::FileExt;
            Ok(of
                .file
                .read()
                .as_ref()
                .context("file is None")?
                .write_all_at(buf, offset)?)
        }
        #[cfg(target_family = "windows")]
        {
            use std::os::windows::fs::FileExt;
            // RILLIO (Change 5): sparse before the first write, also for a
            // file an older version sized without the flag.
            of.mark_sparse_once();
            let g = of.file.read();
            let f = g.as_ref().context("file is None")?;
            rillio_pwrite_all_with(offset, buf, |b, o| f.seek_write(b, o))
        }
        #[cfg(not(any(target_family = "unix", target_family = "windows")))]
        {
            use std::io::{Read, Seek, SeekFrom, Write};
            let mut g = of.file.write();
            let mut f = g.as_ref().context("file is None")?;
            f.seek(SeekFrom::Start(offset))?;
            Ok(f.write_all(buf)?)
        }
    }

    fn remove_file(&self, _file_id: usize, filename: &Path) -> anyhow::Result<()> {
        Ok(std::fs::remove_file(self.output_folder.join(filename))?)
    }

    fn ensure_file_length(&self, file_id: usize, len: u64) -> anyhow::Result<()> {
        // RILLIO (Change 5): sparse before it is sized.
        #[cfg(windows)]
        self.opened_files[file_id].mark_sparse_once();
        Ok(self.opened_files[file_id]
            .file
            .write()
            .as_ref()
            .context("file is None")?
            .set_len(len)?)
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            opened_files: self
                .opened_files
                .iter()
                .map(|f| f.take_clone())
                .collect::<anyhow::Result<Vec<_>>>()?,
            output_folder: self.output_folder.clone(),
        }))
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        let path = self.output_folder.join(path);
        if !path.is_dir() {
            anyhow::bail!("cannot remove dir: {path:?} is not a directory")
        }
        if std::fs::read_dir(&path)?.count() == 0 {
            std::fs::remove_dir(&path).with_context(|| format!("error removing {path:?}"))
        } else {
            warn!("did not remove {path:?} as it was not empty");
            Ok(())
        }
    }

    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let mut files = Vec::<OpenedFile>::new();
        for file_details in metadata.file_infos.iter() {
            let mut full_path = self.output_folder.clone();
            let relative_path = &file_details.relative_filename;
            full_path.push(relative_path);

            if file_details.attrs.padding {
                files.push(OpenedFile::new_dummy());
                continue;
            };
            std::fs::create_dir_all(full_path.parent().context("bug: no parent")?)?;
            let f = if shared.options.allow_overwrite {
                OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&full_path)
                    .with_context(|| format!("error opening {full_path:?} in read/write mode"))?
            } else {
                // create_new does not seem to work with read(true), so calling this twice.
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&full_path)
                    .with_context(|| {
                        format!(
                            "error creating a new file (because allow_overwrite = false) {:?}",
                            &full_path
                        )
                    })?;
                OpenOptions::new().read(true).write(true).open(&full_path)?
            };
            files.push(OpenedFile::new(f));
        }

        self.opened_files = files;
        Ok(())
    }
}
