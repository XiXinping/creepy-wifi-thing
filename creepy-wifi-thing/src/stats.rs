use crate::{CSI_LEN, MAX_PACKETS, NUM_SUBCARRIERS};
use core::convert::From;
use core::iter::Iterator;
use heapless::{Deque, Vec};
use micromath::statistics::{Mean, StdDev, Variance};

fn turbulence(amps: &[f32]) -> f32 {
    if amps.is_empty() {
        return f32::NAN;
    }
    let mean = amps.iter().copied().mean();
    let std_dev = amps.stddev();

    std_dev / mean
}

fn turbulence_variance(csi_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> f32 {
    csi_matrix
        .iter()
        .map(|pkt| turbulence(pkt.as_slice()))
        .into_iter()
        .collect::<Vec<f32, NUM_SUBCARRIERS>>()
        .variance()
}

fn temporal_turbulence(csi_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> Vec<f32, NUM_SUBCARRIERS> {
    (0..NUM_SUBCARRIERS)
        .map(|sc_idx| {
            turbulence(
                csi_matrix
                    .iter()
                    .map(|pkt| pkt[sc_idx])
                    .collect::<Vec<f32, NUM_SUBCARRIERS>>()
                    .as_slice(),
            )
        })
        .collect()
}

fn rolling_variance(csi_matrix: &[Vec<f32, NUM_SUBCARRIERS>]) -> Vec<f32, NUM_SUBCARRIERS> {
    (0..NUM_SUBCARRIERS)
        .map(|sc_idx| {
            csi_matrix
                .iter()
                .map(|pkt| pkt[sc_idx])
                .collect::<Vec<f32, NUM_SUBCARRIERS>>()
                .variance()
        })
        .collect()
}
