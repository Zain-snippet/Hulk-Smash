//! Hulk-Smash native Windows setup and helper library.
//!
//! This package builds only the `hulk-setup.exe` and `hulk-helper.exe` GUI
//! binaries. The clean-room architecture and verified target facts are recorded
//! in `plan.md`.

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
compile_error!("Hulk-Smash builds only for x86_64 Windows 10/11.");

pub mod helper;
pub mod setup;
pub mod shared;
