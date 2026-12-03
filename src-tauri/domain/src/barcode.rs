fn check_digit(body: &[u8]) -> u8 {
    let sum: u16 = body
        .iter()
        .rev()
        .enumerate()
        .map(|(index, digit)| {
            let weight = if index % 2 == 0 { 3 } else { 1 };
            u16::from(digit - b'0') * weight
        })
        .sum();
    ((10 - sum % 10) % 10) as u8
}

/// Validate a numeric GTIN. Preserve leading zeros.
pub fn is_valid_gtin(code: Option<&str>) -> bool {
    let Some(code) = code else { return false };
    let code = code.trim_matches(|c| c <= '\u{20}').as_bytes();
    matches!(code.len(), 8 | 12 | 13 | 14)
        && code.iter().all(u8::is_ascii_digit)
        && code.iter().any(|&digit| digit != b'0')
        && check_digit(&code[..code.len() - 1]) == code[code.len() - 1] - b'0'
}

/// Complete a twelve-digit EAN-13 body with its check digit.
pub fn ean13_from_prefix12(body: &str) -> Option<String> {
    let digits = body.as_bytes();
    if digits.len() != 12 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut code = String::from(body);
    code.push(char::from(b'0' + check_digit(digits)));
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_catalog_examples() {
        for code in [
            "3017620422003",
            "8934563215057",
            "96385074",
            "036000291452",
            " 10012345000017 ",
        ] {
            assert!(is_valid_gtin(Some(code)), "{code}");
        }
        for code in [
            "SP023394",
            "QM004287",
            "3017620422004",
            "0000000000000",
            "12345",
        ] {
            assert!(!is_valid_gtin(Some(code)), "{code}");
        }
        assert!(!is_valid_gtin(None));
    }

    #[test]
    fn generates_internal_ean_with_check_digit() {
        assert_eq!(
            ean13_from_prefix12("290000000000").as_deref(),
            Some("2900000000001")
        );
        assert_eq!(ean13_from_prefix12("29000000000X"), None);
        assert_eq!(ean13_from_prefix12("29"), None);
    }
}
