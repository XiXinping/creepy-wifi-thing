//! **Emitter** — unassociated transmit-only channel sounding.
//!
//! | Attribute | Value |
//! |---|---|
//! | Mode | Emitter (raw sounding) |
//! | Session role | none — it sounds for whoever listens, in no session |
//! | Sensing role | Transmitter — the sounding frames *are* the network's traffic |
//! | Reporting | None — it measures nothing, so it has nothing to report |
//!
//! None of these is settable, so `CsiNode::emitter` takes no role arguments and no measurement
//! setup: a **sensing transmitter that reports nothing**, a node that puts known energy into the
//! channel and measures nothing. See `docs/network-model.md`.
//!
//! Because the frames carry no meaning, an emitter needs no peer, no handshake and no protocol.
//! Pair it with any number of `sniffer` nodes on the same primary channel; adding receivers costs
//! the emitter nothing, and several emitters can share one receiver because each frame carries its
//! transmitter's MAC.
//!
//! ## Transport is chosen by the chip, not by you
//!
//! On the ESP32-C5 and C6 the frames are raw-injected with `esp_wifi_80211_tx`. On every other
//! supported part they go out as ESP-NOW broadcasts instead, because **raw injection does not
//! radiate on the ESP32-S3**: the call reports success for every frame and nothing arrives. The
//! crate picks the transport that works for the chip you built for, so there is no knob here to set
//! wrong. See `docs/emitter-support.md`.
//!
//! ## Bandwidth
//!
//! [`EmitterPhy`]'s HT20/HT40 are plain 802.11n and work on every supported chip. On the ESP32-C5
//! and C6, `HE20` forces 802.11ax HE20 instead; pair it with a `sniffer` built with `HE20 = true`,
//! which captures the ~242-subcarrier HE-LTF. HT40 needs room in the band:
//! `Ht40Above` on channel 7 occupies up to channel 11 and `Ht40Below` occupies down to channel 3, so
//! a primary too close to the edge silently falls back. Confirm it engaged at the *receiver*, not
//! here: a subcarrier count >= 100 (commonly ~117) is HT40, ~53/~56 means fallback.
//!
//! Build / run:
//!   cargo esp32c6 --example emitter
//!   cargo esp32c5 --example emitter   # `CHANNEL >= 36` selects 5 GHz automatically

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_csi_rs::logging::logging::{LogMode, init_logger};
use esp_csi_rs::{CsiNode, EmitterConfig, EmitterPhy, NodeHardware};
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;
use esp_radio::wifi::WifiController;
use {esp_backtrace as _, esp_println as _};

extern crate alloc;

// ── Knobs ───────────────────────────────────────────────────────────────────────────────────────

/// Primary channel. Every node in the capture set must agree on it.
const CHANNEL: u8 = 7;

/// `Ht20`, `Ht40Above` or `Ht40Below`. HT40 roughly doubles the subcarriers.
const PHY: EmitterPhy = EmitterPhy::Ht20;

const PERIOD: Duration = Duration::from_millis(1);

/// Address a specific receiver instead of broadcasting. Broadcast is the default; unicasting to
/// one receiver tends to raise *that* receiver's CSI callback rate.
const DST_MAC: Option<[u8; 6]> = None;

/// Max TX power in 0.25 dBm steps, range [8, 84]; 80 = 20 dBm. esp-radio's default is 20 (5 dBm).
/// The driver may cap it lower per PHY rate.
/// See: https://docs.espressif.com/projects/rust/esp-radio/1.0.0-beta.1/esp32/esp_radio/wifi/struct.WifiController.html#method.set_max_tx_power
const TX_POWER_MAX: i8 = 84;

// ────────────────────────────────────────────────────────────────────────────────────────────────

static WIFI_CONTROLLER: static_cell::StaticCell<WifiController<'static>> =
    static_cell::StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();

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

    // Set GPIO 3 to low to enable toggling between the external antenna and the internal antenna
    Output::new(peripherals.GPIO3, Level::Low, OutputConfig::default());

    Timer::after_millis(100).await;

    // Set GPIO 14 to high to enable the external antenna
    Output::new(peripherals.GPIO14, Level::High, OutputConfig::default());

    // `WifiController::new` already started Wi-Fi in STA mode, and the emitter's bring-up stays in
    // STA mode, so this survives into `node.run()`.
    // Must happen here: `NodeHardware` takes the controller's only `&mut`.
    controller
        .set_max_tx_power(TX_POWER_MAX)
        .expect("Failed to set TX power");

    let mut emitter = EmitterConfig::new(CHANNEL, PHY).with_period(PERIOD);
    if let Some(mac) = DST_MAC {
        emitter = emitter.with_dst_mac(mac);
    }

    println!(
        "Starting emitter (sensing transmitter) — channel {}, {} ms period",
        CHANNEL,
        PERIOD.as_millis()
    );

    let hardware = NodeHardware::new(controller);
    let mut node = CsiNode::emitter(emitter, hardware);

    let started = Instant::now();
    node.run().await;

    loop {
        println!("Emitter stopped after {} s", started.elapsed().as_secs());
        Timer::after(Duration::from_secs(5)).await;
    }
}
