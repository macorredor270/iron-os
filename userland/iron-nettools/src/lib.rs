//! `traer` (curl) and `conectar` (ssh): everything that needs no syscalls.
//! Both protocols run over `iron_net::tls::Transport`.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod bcrypt;
pub mod http;
pub mod pkg;
pub mod ssh;
pub mod sshfiles;
