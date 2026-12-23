//! Exact fraction/ratio formatting (metrics.md «Формат значений»).
//!
//! Values are computed in integers / rationals and rounded half away from zero
//! to 4 decimal places (basis points of a fraction). No f64 in the hot path.

/// Round `num/den` half away from zero to `decimals` places after the point.
pub fn round_ratio(num: i128, den: i128, decimals: u32) -> Option<String> {
    if den == 0 {
        return None;
    }
    let scale = 10_i128.pow(decimals);
    let scaled = num.checked_mul(scale)?;
    // half away from zero: (|scaled| + |den|/2) / |den|, then restore sign.
    let abs_scaled = scaled.unsigned_abs() as i128;
    let abs_den = den.unsigned_abs() as i128;
    let rounded = (abs_scaled + abs_den / 2) / abs_den;
    let signed = if (scaled < 0) ^ (den < 0) {
        -rounded
    } else {
        rounded
    };
    Some(format_fixed(signed, decimals))
}

fn format_fixed(scaled: i128, decimals: u32) -> String {
    let scale = 10_i128.pow(decimals);
    let neg = scaled < 0;
    let abs = scaled.unsigned_abs();
    let whole = abs / scale as u128;
    let frac = abs % scale as u128;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&whole.to_string());
    out.push('.');
    let frac_str = format!("{:0width$}", frac, width = decimals as usize);
    out.push_str(&frac_str);
    out
}

/// Round a change ratio (already as num/den) to 4 decimals.
pub fn round_change(num: i128, den: i128) -> Option<String> {
    round_ratio(num, den, 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_away_from_zero() {
        // 1/6 = 0.1666… → 0.1667 at 4 dp
        assert_eq!(round_ratio(1, 6, 4).as_deref(), Some("0.1667"));
        // 1/3 = 0.3333…
        assert_eq!(round_ratio(1, 3, 4).as_deref(), Some("0.3333"));
        // -1/6 → -0.1667
        assert_eq!(round_ratio(-1, 6, 4).as_deref(), Some("-0.1667"));
    }

    #[test]
    fn exact_quarters() {
        assert_eq!(round_ratio(1, 4, 4).as_deref(), Some("0.2500"));
        assert_eq!(round_ratio(0, 10, 4).as_deref(), Some("0.0000"));
    }

    #[test]
    fn zero_denominator() {
        assert!(round_ratio(1, 0, 4).is_none());
    }
}
