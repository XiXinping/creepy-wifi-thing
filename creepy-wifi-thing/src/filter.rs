use core::f32::consts::PI;
use heapless::Vec;
use micromath::F32Ext;

/// A simple 1 pole low-pass IIR filter. The difference equation for this is:
/// y[n] = a * x[n] + (1−a) * y[n−1]
#[derive(Copy, Clone)]
pub struct LowPassIirFilter {
    alpha: f32,
    y_prev: f32,
}

impl LowPassIirFilter {
    pub fn new(sample_rate_hz: f32, cutoff_hz: f32) -> Self {
        // 1 − e^(−2π * cutoff_frequency/sample_rate)
        let alpha = (2.0 * PI * cutoff_hz / sample_rate_hz).exp().recip();
        Self { alpha, y_prev: 0.0 }
    }

    /// Feeds a single input through the IIR filter.
    pub fn process(&mut self, x: f32) -> f32 {
        self.alpha * x + (1.0 - self.alpha) * self.y_prev
    }

    /// Feeds an array of values one-by-one through the IIR filter.
    pub fn process_sequential_slice(&mut self, slice: &[f32], out: &mut [f32]) {
        for (i, x) in slice.iter().enumerate() {
            out[i] = self.process(*x)
        }
    }

    /// Reset the IIR filter back to its original state.
    pub fn reset(&mut self) {
        self.y_prev = 0.0;
    }
}

/// An array of low-pass IIR filters for processing inputs in parallel.
#[derive(Copy, Clone)]
pub struct LowPassIirFilterArray<const N: usize> {
    filters: [LowPassIirFilter; N],
}

impl<const N: usize> LowPassIirFilterArray<N> {
    pub fn new(sample_rate_hz: f32, cutoff_hz: f32) -> Self {
        Self {
            filters: [LowPassIirFilter::new(sample_rate_hz, cutoff_hz); N],
        }
    }

    /// Feeds each input through its own IIR filter.
    pub fn process_vec(&mut self, vec: Vec<f32, N>) -> Vec<f32, N> {
        self.filters
            .iter_mut()
            .zip(vec)
            .map(|(filter, x)| filter.process(x))
            .collect()
    }
    /// Feeds each input through its own IIR filter.
    pub fn process_array(&mut self, vec: [f32; N]) -> Vec<f32, N> {
        self.filters
            .iter_mut()
            .zip(vec)
            .map(|(filter, x)| filter.process(x))
            .collect()
    }
}
