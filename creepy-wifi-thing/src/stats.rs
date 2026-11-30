use crate::{CSI_LEN, MAX_PACKETS, NUM_SUBCARRIERS};
use core::convert::From;
use core::iter::Iterator;
use heapless::{Deque, Vec};
use micromath::statistics::{Mean, StdDev, Variance};

pub fn turbulence(amps: &[f32]) -> f32 {
    if amps.is_empty() {
        return f32::NAN;
    }
    let mean = amps.iter().copied().mean();
    let std_dev = amps.stddev();

    std_dev / mean
}

pub fn turbulence_variance(amp_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> f32 {
    let mut count: u32 = 0;
    let mut mean: f32 = 0.0;
    let mut sum_sq: f32 = 0.0;

    for pkt in amp_matrix {
        let pkt_turb = turbulence(pkt.as_slice());

        count += 1;
        mean += (pkt_turb - mean) / count as f32;
        sum_sq += (pkt_turb - mean) * (pkt_turb - mean);
    }

    if count < 2 {
        0.0
    } else {
        sum_sq / (count - 1) as f32
    }
}

pub fn temporal_turbulence(csi_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> Vec<f32, NUM_SUBCARRIERS> {
    (0..NUM_SUBCARRIERS)
        .map(|sc_idx| {
            turbulence(
                csi_matrix
                    .iter()
                    .map(|pkt| pkt[sc_idx])
                    .collect::<Vec<f32, MAX_PACKETS>>()
                    .as_slice(),
            )
        })
        .collect()
}

pub fn rolling_variance(csi_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> Vec<f32, NUM_SUBCARRIERS> {
    (0..NUM_SUBCARRIERS)
        .map(|sc_idx| {
            csi_matrix
                .iter()
                .map(|pkt| pkt[sc_idx])
                .collect::<Vec<f32, MAX_PACKETS>>()
                .variance()
        })
        .collect()
}
