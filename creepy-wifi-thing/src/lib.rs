#![no_std]

pub const NUM_SUBCARRIERS: usize = 64;
pub const CSI_LEN: usize = NUM_SUBCARRIERS * 2;
pub const MAX_PACKETS: usize = 200;
pub const ALLOWED_SUBCARRIERS: [usize; 12] = [4, 8, 13, 18, 23, 28, 36, 41, 46, 51, 56, 60];
pub const NUM_ALLOWED_SUBCARRIERS: usize = ALLOWED_SUBCARRIERS.len();

pub mod filter;
pub mod nbvi;
pub mod stats;
