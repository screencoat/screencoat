//! Types and file operations shared by capture and persistent settings.
mod atomic;
pub use atomic::atomic_write;
pub mod watermark;
