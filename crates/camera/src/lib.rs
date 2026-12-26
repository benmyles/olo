//! Cameras, in process: V4L2 on Linux, stubbed cleanly on platforms without V4L2.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(not(target_os = "linux"))]
mod nonlinux;
#[cfg(not(target_os = "linux"))]
pub use nonlinux::*;
