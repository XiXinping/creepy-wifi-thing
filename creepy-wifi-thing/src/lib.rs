#![no_std]

pub const NUM_SUBCARRIERS: usize = 64;
pub const CSI_LEN: usize = NUM_SUBCARRIERS * 2;
pub const MAX_PACKETS: usize = 512;

pub mod stats;
