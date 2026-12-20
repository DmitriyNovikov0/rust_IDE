//! The tool process: a PTY the window can read and write.
//! Artisan, Composer, and npm run here later. This slice only starts a shell.

mod session;

pub use session::{log_path, PtySession};
