use super::types::RadioParams;
use serde_json::{Map, Value};

/// Observer status carries frequency (MHz), bandwidth (kHz), SF and CR.
/// Keep unit normalization for older serial-derived CSV values.
pub(super) fn parse_radio_params(object: &Map<String, Value>) -> RadioParams {
    let Some(radio) = object.get("radio").and_then(Value::as_str) else {
        return RadioParams::default();
    };
    let mut fields = radio
        .split(',')
        .map(|value| value.trim().parse::<f64>().ok());
    let (Some(Some(mut freq)), Some(Some(mut bw)), Some(Some(sf)), Some(Some(cr)), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return RadioParams::default();
    };
    if freq > 10_000_000.0 {
        freq /= 1_000_000.0;
    } else if freq > 10_000.0 {
        freq /= 1_000.0;
    }
    if bw > 1_000.0 {
        bw /= 1_000.0;
    }
    RadioParams {
        freq: Some(freq),
        bw: Some(bw),
        sf: Some(sf),
        cr: Some(cr),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(radio: &str) -> RadioParams {
        parse_radio_params(serde_json::json!({"radio": radio}).as_object().unwrap())
    }

    #[test]
    fn observer_csv_is_normalized_and_validated() {
        let radio = params("869.525000,62.5,7,5");
        assert_eq!(radio.freq, Some(869.525));
        assert_eq!(radio.bw, Some(62.5));
        assert!(radio.valid());
        assert_eq!(params("869525000,62500,7,5"), radio);
        assert_eq!(params("869525,62.5,7,5"), radio);
        for invalid in [
            "",
            "unknown",
            "0,0,0,0",
            "NaN,62.5,7,5",
            "869.525,62.5,7",
            "0,869.525,62.5,7,5",
            "869.525MHz BW62.5 SF7 CR5",
        ] {
            assert!(!params(invalid).valid(), "{invalid}");
        }
        assert!(
            !parse_radio_params(
                serde_json::json!({"freq":869.525,"bw":62.5,"sf":7,"cr":5})
                    .as_object()
                    .unwrap()
            )
            .valid()
        );
    }
}
