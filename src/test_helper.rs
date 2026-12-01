pub fn round(num: f64) -> f64 {
    (num * 1000.0).round() / 1000.00
}

macro_rules! test_indicator {
    ($i:tt) => {
        #[test]
        fn test_indicator() {
            use chrono::TimeZone;

            // Create a fixed timestamp for testing
            let timestamp = Utc.with_ymd_and_hms(2023, 1, 1, 0, 0, 0).unwrap();

            // ensure Default trait is implemented
            let mut indicator = $i::default();

            // ensure Next<f64> is implemented
            // Provide a tuple with the timestamp and the value
            let first_output = indicator.next((timestamp, 12.3));

            // ensure Reset is implemented and works correctly
            indicator.reset();
            assert_eq!(indicator.next((timestamp, 12.3)), first_output);

            // ensure Display is implemented
            let _ = format!("{}", indicator);
        }
    };
}
