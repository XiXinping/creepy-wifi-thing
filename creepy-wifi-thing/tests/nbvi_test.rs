#![no_std]
#![no_main]

esp_bootloader_esp_idf::esp_app_desc!();

#[cfg(test)]
#[embedded_test::tests(executor = esp_rtos::embassy::Executor::new())]
mod tests {
    use creepy_wifi_thing::NUM_SUBCARRIERS;
    use creepy_wifi_thing::nbvi::{Amps, BAND_SIZE, WINDOW, calibrate, percentile};

    #[init]
    fn init() {
        let peripherals = esp_hal::init(esp_hal::Config::default());
        let timg0 = esp_hal::timer::timg::TimerGroup::new(peripherals.TIMG0);
        esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);
    }

    #[test]
    fn percentile_interpolates() {
        assert_eq!(percentile(&mut [4.0, 1.0, 3.0, 2.0, 5.0], 25.0), 2.0);
        assert_eq!(percentile(&mut [1.0, 2.0], 50.0), 1.5);
    }

    #[test]
    fn picks_steady_spaced_subcarriers() {
        let mut rows = [[0u8; NUM_SUBCARRIERS]; WINDOW + 100];
        for (t, row) in rows.iter_mut().enumerate() {
            for sc in 8..NUM_SUBCARRIERS {
                let jitter = ((t * 7 + sc * 13) % 5) as u8;
                row[sc] = if sc < 24 { 40 + 4 * jitter } else { 60 + jitter / 4 };
            }
        }
        let rows: &[Amps] = &rows;
        let (band, threshold) = calibrate(rows).unwrap();
        assert_eq!(band.len(), BAND_SIZE);
        assert!(band.iter().all(|&sc| sc >= 24));
        assert!(band.windows(2).all(|w| w[1] - w[0] >= 2));
        assert!(threshold.is_finite() && threshold >= 0.0);
    }
}
