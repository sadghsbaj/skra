#![no_main]

use libfuzzer_sys::fuzz_target;
use skra_model::{ApiName, Decimal, DisplayName, IsoDate};

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = ApiName::new(text);
        let _ = DisplayName::new(text);
        let _ = text.parse::<IsoDate>();
        if let Ok(dec) = text.parse::<Decimal>() {
            let formatted = dec.to_string();
            let reparsed = formatted.parse::<Decimal>();
            assert_eq!(reparsed.ok(), Some(dec));
        }
    }
});
