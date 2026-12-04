use crate::NUM_SUBCARRIERS;
use crate::stats::turbulence;
use heapless::Vec;
use micromath::F32Ext;
use micromath::statistics::Variance;

pub const BAND_SIZE: usize = 12;
#[cfg(not(feature = "esp32c5"))]
pub const CALIB_PACKETS: usize = 700;
#[cfg(feature = "esp32c5")]
pub const CALIB_PACKETS: usize = 600;
pub const WINDOW: usize = 200;
pub const WINDOW_STEP: usize = 50;
pub const MV_WINDOW: usize = 100;
pub const ALPHA: f32 = 0.5;
pub const THRESHOLD_PERCENTILE: f32 = 92.0;
pub const THRESHOLD_FACTOR: f32 = 1.1;

pub type Amps = [f32; NUM_SUBCARRIERS];
pub type Band = Vec<usize, BAND_SIZE>;

pub fn amps(bytes: &[i8]) -> Amps {
    let mut out = [0.0; NUM_SUBCARRIERS];
    for (a, c) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let (x, y) = (c[0] as f32, c[1] as f32);
        *a = (x * x + y * y).sqrt();
    }
    out
}

pub fn band_turbulence(amps: &Amps, band: &[usize]) -> f32 {
    let v: Vec<f32, BAND_SIZE> = band.iter().map(|&sc| amps[sc] as f32).collect();
    turbulence(&v)
}

pub fn moving_variance<const C: usize>(rows: &[Amps], band: &[usize]) -> Vec<f32, C> {
    let turbs: Vec<f32, C> = rows
        .iter()
        .map(|r| band_turbulence(r, band))
        .filter(|t| t.is_finite())
        .collect();
    turbs.windows(MV_WINDOW).map(|w| w.variance()).collect()
}

pub fn percentile(v: &mut [f32], p: f32) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_unstable_by(f32::total_cmp);
    let pos = p / 100.0 * (v.len() - 1) as f32;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    v[lo] + (v[hi] - v[lo]) * (pos - lo as f32)
}

pub fn adaptive_threshold(mv: &mut [f32]) -> f32 {
    percentile(mv, THRESHOLD_PERCENTILE) * THRESHOLD_FACTOR
}

pub fn select_band(window: &[Amps]) -> Band {
    let n = window.len() as f32;
    let mut mean = [0f32; NUM_SUBCARRIERS];
    let mut nbvi = [f32::INFINITY; NUM_SUBCARRIERS];
    for sc in 0..NUM_SUBCARRIERS {
        let m = window.iter().map(|r| r[sc] as f32).sum::<f32>() / n;
        let var = window
            .iter()
            .map(|r| (r[sc] as f32 - m).powi(2))
            .sum::<f32>()
            / n;
        mean[sc] = m;
        if m > 0.0 {
            let std = var.sqrt();
            nbvi[sc] = ALPHA * (std / (m * m)) + (1.0 - ALPHA) * (std / m);
        }
    }

    let gate = percentile(&mut mean.clone(), 25.0);
    let mut order: Vec<usize, NUM_SUBCARRIERS> =
        (0..NUM_SUBCARRIERS).filter(|&sc| mean[sc] > gate).collect();
    order.sort_unstable_by(|&a, &b| nbvi[a].total_cmp(&nbvi[b]));

    let mut band = Band::new();
    for sc in order {
        if band.iter().all(|&b| b.abs_diff(sc) >= 2) && band.push(sc).is_err() {
            break;
        }
    }
    band.sort_unstable();
    band
}

pub fn calibrate(rows: &[Amps]) -> Option<(Band, f32)> {
    let mut best: Option<(f32, Band)> = None;
    for start in (0..=rows.len().checked_sub(WINDOW)?).step_by(WINDOW_STEP) {
        let window = &rows[start..start + WINDOW];
        let band = select_band(window);
        let threshold = adaptive_threshold(&mut moving_variance::<WINDOW>(window, &band));
        let mv = moving_variance::<CALIB_PACKETS>(rows, &band);
        if mv.is_empty() {
            continue;
        }
        let fp = mv.iter().filter(|&&v| v > threshold).count() as f32 / mv.len() as f32;
        if best.as_ref().is_none_or(|(b, _)| fp < *b) {
            best = Some((fp, band));
        }
    }
    let (_, band) = best?;
    let threshold = adaptive_threshold(&mut moving_variance::<CALIB_PACKETS>(rows, &band));
    Some((band, threshold))
}
