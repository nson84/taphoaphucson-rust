/// Payment methods stored by the existing POS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaymentMethod {
    Cash,
    Transfer,
    Card,
    Wallet,
    Debt,
    Mixed,
}

/// Adjustment to add to an invoice subtotal already rounded to two decimals.
/// Both the input and output use hundredths of a đồng.
pub fn invoice_rounding(method: PaymentMethod, subtotal: i64) -> i64 {
    const STEP: i64 = 100_000;
    if subtotal <= 0
        || !matches!(
            method,
            PaymentMethod::Cash | PaymentMethod::Debt | PaymentMethod::Mixed
        )
    {
        return 0;
    }
    (STEP - subtotal % STEP) % STEP
}

#[cfg(test)]
mod tests {
    use super::{invoice_rounding, PaymentMethod::*};

    #[test]
    fn only_cash_and_debt_methods_round_up() {
        for method in [Cash, Debt, Mixed] {
            assert_eq!(invoice_rounding(method, 1_050_000), 50_000);
        }
        for method in [Transfer, Card, Wallet] {
            assert_eq!(invoice_rounding(method, 1_050_000), 0);
        }
    }

    #[test]
    fn preserves_fractional_precision_and_already_rounded_totals() {
        assert_eq!(invoice_rounding(Cash, 1_099_999), 1);
        assert_eq!(invoice_rounding(Cash, 1_100_000), 0);
        assert_eq!(invoice_rounding(Cash, 0), 0);
        assert_eq!(invoice_rounding(Cash, -1), 0);
    }
}
pub mod attempt_limiter;
pub mod barcode;
pub mod payment;
pub mod stock;
