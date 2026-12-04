mod fs;
mod mmap;
mod opened_file;
// RILLIO (vendor/README-RILLIO.md, Change 5).
mod sparse;

pub use fs::{FilesystemStorage, FilesystemStorageFactory};
// RILLIO (vendor/README-RILLIO.md, Change 4): the read contract under test.
#[doc(hidden)]
pub use fs::rillio_pread_exact;
pub use fs::rillio_pwrite_all_with;
pub use mmap::{MmapFilesystemStorage, MmapFilesystemStorageFactory};
