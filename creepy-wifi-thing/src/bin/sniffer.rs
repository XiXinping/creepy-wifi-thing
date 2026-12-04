//! **Sniffer** — promiscuous capture on a locked channel.
//!
//! | Attribute | Value |
//! |---|---|
//! | Mode | Wi-Fi sniffer |
//! | Session role | none (observer) — it neither originates nor answers the traffic it measures |
//! | Sensing role | Receiver — it never transmits |
//! | Reporting | `REPORTING` below — `Report`, `ThresholdBased` or `Decimate`; never `None`, since a sniffer that does not report observes nothing |
//!
//! Neither role is settable, so `CsiNode::sniffer` takes no role arguments. See
//! `docs/network-model.md`.
//!
//! This is the only mode that needs no second device: the traffic it measures is whatever is
//! already on air. Point it at a channel with an `emitter` on it and it becomes the receiving half
//! of a controlled pairing instead — nothing about the node changes, only what is transmitting.
//!
//! Frames are attributed by transmitter MAC, so several emitters can share one sniffer and the
//! per-source rate below separates them. If a source's rate is lower than the emitter's configured
//! frame rate, the gap is what the sniffer missed. Each line also names the PPDU format and the
//! subcarrier layout the buffer was captured in (`CsiPayload::EspRaw`'s `LayoutId`).
//!
//! `REPORTING` decides how many measurements leave the node: every one, every *n*th, or only while
//! the channel is moving. On the ESP32-C5 / C6, `HE20` switches to HE-LTF capture for an HE20
//! emitter (`EmitterPhy::He20`): ~242 subcarriers instead of the 53 of the legacy field.
//!
//! Build / run:
//!   cargo esp32c6 --example sniffer
//!
//! Replace `esp32c6` with any supported chip — every chip can measure.

#![no_std]
#![no_main]

use creepy_wifi_thing::filter::LowPassIirFilterArray;
use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Duration, Timer};
use esp_csi_rs::csi::CsiPacket;
use esp_csi_rs::logging::logging::{LogMode, init_logger};
use esp_csi_rs::wire::{CsiPayload, PpduFormat};
use esp_csi_rs::{
    CsiConfig, CsiNode, CsiNodeClient, MeasurementSetup, NodeHardware, Reporting, Threshold,
    WifiSnifferConfig, set_csi_callback,
};
use esp_hal::clock::CpuClock;
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;
use esp_radio::wifi::WifiController;
use heapless::{Deque, Vec};
use {esp_backtrace as _, esp_println as _};

use micromath::F32Ext;
use micromath::statistics::Variance;

use creepy_wifi_thing::stats::{rolling_variance, temporal_turbulence, turbulence_variance};

use creepy_wifi_thing::nbvi::{
    self, Amps, BAND_SIZE, Band, CALIB_PACKETS, MV_WINDOW, band_turbulence,
};
use creepy_wifi_thing::{CSI_LEN, MAX_PACKETS, NUM_SUBCARRIERS};
extern crate alloc;

/// Channel to lock. Must match the emitter's primary channel when pairing with one.
const CHANNEL: u8 = 7;

/// `Report { to }`, `ThresholdBased(..)` or `Decimate(n)`. A threshold must be calibrated: run
/// with `Threshold::new(level, hold_ms).variation_only()` first and read the scores a still room
/// gives.
const REPORTING: Reporting = Reporting::HOST;
#[allow(dead_code)]
const EXAMPLE_THRESHOLD: Threshold = Threshold::new(6000, 500);

/// HE-LTF capture (ESP32-C5 / C6 only).
const HE20: bool = false;

/// How many distinct transmitters to track.
const MAX_SOURCES: usize = 4;

const EMITTER_MAC: Option<[u8; 6]> = Some([0x10, 0xBD, 0xA3, 0xAD, 0x9F, 0xC8]);

static WIFI_CONTROLLER: static_cell::StaticCell<WifiController<'static>> =
    static_cell::StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();

static CSI_DATA: Mutex<
    CriticalSectionRawMutex,
    core::cell::RefCell<heapless::Deque<Vec<i8, CSI_LEN>, MAX_PACKETS>>,
> = Mutex::new(core::cell::RefCell::new(Deque::new()));

static AMPS: Mutex<
    CriticalSectionRawMutex,
    core::cell::RefCell<heapless::Deque<Vec<f32, NUM_SUBCARRIERS>, MAX_PACKETS>>,
> = Mutex::new(core::cell::RefCell::new(Deque::new()));

static PKT_TURBS: Mutex<
    CriticalSectionRawMutex,
    core::cell::RefCell<heapless::Deque<f32, MAX_PACKETS>>,
> = Mutex::new(core::cell::RefCell::new(Deque::new()));

const AUTO_THRESHOLD: bool = true;
const TURB_THRESH: f32 = 0.0016;
const LP_RATE_HZ: f32 = 400.0;
const LP_CUTOFF_HZ: f32 = 11.0;
const BAND: [usize; BAND_SIZE] = [12, 14, 16, 18, 20, 24, 28, 36, 40, 44, 48, 52];

//fn on_csi(packet: &CsiPacket) {
//    if let Some(header) = packet.frame.header
//        && let Some(mac) = EMITTER_MAC
//        && header.addr2 != mac
//    {
//        return;
//    }
//    //packet.clone().print_csi_w_metadata();
//    let csi_bytes: Vec<i8, CSI_LEN> = match packet.frame.payload.clone() {
//        CsiPayload::EspRaw { bytes, .. } => {
//            if bytes.len() < CSI_LEN {
//                return;
//            }
//            Vec::from_slice(&bytes[0..CSI_LEN]).unwrap()
//        }
//        _ => return,
//    };
//
//    // Iterate over each complex value and compute the amplitude for each subcarrier.
//    let amps: Vec<f32, NUM_SUBCARRIERS> = csi_bytes
//        .chunks_exact(2)
//        .map(|c| ((c[0] as f32 * c[0] as f32) + (c[1] as f32 * c[1] as f32)).sqrt())
//        .collect();
//
//    CSI_DATA.lock(|cell| {
//        let mut csi_matrix = cell.borrow_mut();
//        if csi_matrix.is_full() {
//            csi_matrix.pop_front();
//        }
//        let _ = csi_matrix.push_back(csi_bytes);
//    });
//
//    AMPS.lock(|cell| {
//        let mut amp_matrix = cell.borrow_mut();
//        if amp_matrix.is_full() {
//            amp_matrix.pop_front();
//        }
//        let _ = amp_matrix.push_back(amps);
//        let contig_amp_matrix = &amp_matrix.make_contiguous();
//        let turb_var =
//            turbulence_variance(&contig_amp_matrix.get(..50).unwrap_or(contig_amp_matrix));
//        println!("Turb Var: {:.5}", turb_var);
//    });
//}

use embassy_time::Instant;

// internal APIs from esp-idf phy, found by espectre
unsafe extern "C" {
    fn phy_force_rx_gain(force_en: i32, force_value: i32);
    fn phy_fft_scale_force(force_en: bool, force_value: u8);
}

const GAIN_LOCK_PACKETS: i32 = 300;
const MIN_SAFE_AGC: i32 = 30;

static CALIB_BUF: static_cell::ConstStaticCell<[Amps; CALIB_PACKETS]> =
    static_cell::ConstStaticCell::new([[0.0; NUM_SUBCARRIERS]; CALIB_PACKETS]);

async fn next_amps(client: &mut CsiNodeClient) -> (Amps, Option<(u8, i8)>) {
    loop {
        let packet = client.next_csi_packet().await;
        if EMITTER_MAC.is_some() && packet.frame.transmitter() != EMITTER_MAC {
            continue;
        }
        packet.clone().print_csi_w_metadata();
        let CsiPayload::EspRaw { bytes, layout, .. } = &packet.frame.payload else {
            continue;
        };
        // The C5's 106-byte L-LTF buffer holds 12-bit I and Q as little-endian
        // words, so only its first 26 subcarriers (k = 0..=25 of the 0..=26, -26..=-1 order) fit.
        // Each lands at the C6 slot k + 32 so the rest of the pipeline stays unchanged.
        #[cfg(feature = "esp32c5")]
        {
            let Some(seg) = layout.segments().first() else {
                continue;
            };
            let word = |lo: i8, hi: i8| {
                let w = (lo as u8 as i16 | ((hi as u8 as i16) << 8)) & 0xfff;
                if w & 0x800 != 0 { w - 0x1000 } else { w }
            };
            let mut amps = [0.0; NUM_SUBCARRIERS];
            for (k, c) in seg.indices().zip(bytes.chunks_exact(4)) {
                if let Some(a) = amps.get_mut((k + 32) as usize) {
                    let (i, q) = (word(c[0], c[1]) as f32, word(c[2], c[3]) as f32);
                    *a = (i * i + q * q).sqrt();
                }
            }
            return (amps, packet.rx_gain);
        }
        #[cfg(not(feature = "esp32c5"))]
        let _ = layout;
        if bytes.len() < CSI_LEN {
            continue;
        }
        return (nbvi::amps(&bytes[..CSI_LEN]), packet.rx_gain);
    }
}

async fn lock_gain(client: &mut CsiNodeClient) -> bool {
    let (mut agc, mut fft, mut n) = (0i32, 0i32, 0i32);
    while n < GAIN_LOCK_PACKETS {
        if let (_, Some((a, f))) = next_amps(client).await {
            agc += a as i32;
            fft += f as i32;
            n += 1;
        }
    }
    let (agc, fft) = (agc / n, fft / n);
    if agc < MIN_SAFE_AGC {
        println!(
            "Gain lock skipped: AGC {} < {} (too close to emitter)",
            agc, MIN_SAFE_AGC
        );
        return false;
    }
    unsafe {
        phy_fft_scale_force(true, fft as i8 as u8);
        phy_force_rx_gain(1, agc);
    }
    println!("Gain locked: AGC {}, FFT {}", agc, fft);
    true
}

fn unlock_gain() {
    unsafe {
        phy_force_rx_gain(0, 0);
        phy_fft_scale_force(false, 0);
    }
    println!("Gain unlocked");
}

async fn pipeline(mut client: CsiNodeClient) {
    if AUTO_THRESHOLD {
        let locked = lock_gain(&mut client).await;

        let buf = CALIB_BUF.take();
        let mut low_pass = LowPassIirFilterArray::new(LP_RATE_HZ, LP_CUTOFF_HZ);
        let (mut agc_min, mut agc_max) = (u8::MAX, 0u8);
        println!("Calibrating: keep the room still");
        for row in buf.iter_mut() {
            let (amps, gain) = next_amps(&mut client).await;
            *row = low_pass.process_array(amps).into_array().unwrap();
            if let Some((agc, _)) = gain {
                (agc_min, agc_max) = (agc_min.min(agc), agc_max.max(agc));
            }
        }
        println!("Baseline AGC range: {}..={}", agc_min, agc_max);
        let calibration = nbvi::calibrate(buf);

        if locked {
            unlock_gain();
        }
        let Some((band, threshold)) = calibration else {
            panic!("NBVI calibration produced no band");
        };
        println!("NBVI band: {:?}, threshold: {}", band.as_slice(), threshold);
        return csi_task(client, band, threshold).await;
    }

    // The C5 only reports k = 0..=25 (slots 32..=57): keep the BAND entries it has.
    #[cfg(feature = "esp32c5")]
    let band = BAND.iter().copied().filter(|&s| (32..58).contains(&s)).collect();
    #[cfg(not(feature = "esp32c5"))]
    let band = Vec::from(BAND);
    csi_task(client, band, TURB_THRESH).await;
}

async fn csi_task(mut client: CsiNodeClient, band: Band, threshold: f32) {
    let mut pkt_turbs: Deque<f32, MV_WINDOW> = Deque::new();
    let mut count: u32 = 0;
    let mut rate_count: u32 = 0;
    let mut last_rate_time = Instant::now();

    let mut low_pass_filters = LowPassIirFilterArray::new(LP_RATE_HZ, LP_CUTOFF_HZ);

    loop {
        let (amps, _) = next_amps(&mut client).await;
        let low_pass_filtered_amps = &mut low_pass_filters.process_array(amps);
        let pkt_turb =
            band_turbulence(&low_pass_filtered_amps.clone().into_array().unwrap(), &band);

        // Throw out any NaNs
        if !pkt_turb.is_finite() {
            continue;
        }
        if pkt_turbs.is_full() {
            pkt_turbs.pop_front();
        }
        let _ = pkt_turbs.push_back(pkt_turb);
        count += 1;
        rate_count += 1;

        if count.is_multiple_of(MV_WINDOW as u32) && pkt_turbs.len() >= 2 {
            let turb_var = pkt_turbs.make_contiguous().variance();

            // Compute packets/sec over the last 50-packet window
            let elapsed = last_rate_time.elapsed();
            let millis = elapsed.as_millis();
            let pps = if millis > 0 {
                rate_count as f64 * 1000.0 / millis as f64
            } else {
                0.0
            };

            println!(
                "Turbulence Variance: {} (threshold {})",
                turb_var, threshold
            );
            //println!("Packet Rate: {:.1} pps Count: {}", pps, count);
            if turb_var > threshold {
                println!("MOTION DETECTED!");
                println!("\x1b[32mMOTION DETECTED!\x1b[0m");
            } else {
                println!("\x1b[33mMotion NOT Detected!\x1b[0m");
            }

            rate_count = 0;
            last_rate_time = Instant::now();
        }
    }
}

/// HE-LTF acquisition exists only on the 802.11ax parts.
fn csi_config() -> CsiConfig {
    CsiConfig::default()
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    init_logger(spawner, LogMode::EspCsiTool);

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 61440);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    let config_radio = esp_radio::wifi::ControllerConfig::default();
    let wifi_controller = esp_radio::wifi::WifiController::new(peripherals.WIFI, config_radio)
        .expect("Failed to initialize Wi-Fi controller");
    let controller = WIFI_CONTROLLER.init(wifi_controller);

    println!(
        "Starting sniffer (observer, receiver) on channel {}",
        CHANNEL
    );

    let node_handle = CsiNodeClient::new();
    let hardware = NodeHardware::new(controller);
    let mut sniffer = WifiSnifferConfig::default().with_channel(CHANNEL);
    match REPORTING {
        Reporting::Report { to } => sniffer = sniffer.with_report_to(to),
        Reporting::ThresholdBased(t) => sniffer = sniffer.with_threshold(t),
        Reporting::Decimate(n) => sniffer = sniffer.with_decimation(n),
        _ => {}
    }

    let setup = MeasurementSetup::new().acquisition(csi_config());
    let mut node = CsiNode::sniffer(sniffer, setup, hardware);
    node.set_protocol(esp_radio::wifi::Protocol::N);

    //set_csi_callback(on_csi);
    //let _ = &mut node_handle;
    join(node.run(), pipeline(node_handle)).await;

    loop {
        println!("Sniffer stopped");
        Timer::after(Duration::from_secs(5)).await;
    }
}
