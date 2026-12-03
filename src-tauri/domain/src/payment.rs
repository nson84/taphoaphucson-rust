use crate::{invoice_rounding, PaymentMethod};

#[derive(Debug, PartialEq, Eq)]
pub struct Settlement {
    pub method: PaymentMethod,
    pub total: i64,
    pub rounding: i64,
    pub paid: i64,
    pub debt: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SettlementError {
    InvalidAmount,
    DiscountExceedsMerchandise,
    AmountOverflow,
    DebtBelowMinimum,
    InvalidDebtIncrement,
    DebtAboveMaximum,
    CustomerRequired,
}

/// Applies checkout rules to amounts already expressed in hundredths of a đồng.
pub fn settle(
    method: PaymentMethod,
    merchandise: i64,
    discount: i64,
    tendered: i64,
    has_customer_name: bool,
) -> Result<Settlement, SettlementError> {
    use SettlementError::*;

    if merchandise < 0 || discount < 0 || tendered < 0 {
        return Err(InvalidAmount);
    }
    if discount > merchandise {
        return Err(DiscountExceedsMerchandise);
    }

    let subtotal = merchandise - discount;
    let rounding = invoice_rounding(method, subtotal);
    let total = subtotal.checked_add(rounding).ok_or(AmountOverflow)?;
    let paid = if method == PaymentMethod::Debt {
        0
    } else {
        tendered.min(total)
    };
    let debt = total - paid;
    if debt > 0 {
        if debt < 100_000 {
            return Err(DebtBelowMinimum);
        }
        if debt % 50_000 != 0 {
            return Err(InvalidDebtIncrement);
        }
        if debt > 1_000_000_000 {
            return Err(DebtAboveMaximum);
        }
        if !has_customer_name {
            return Err(CustomerRequired);
        }
    }
    let method = if debt > 0 && method != PaymentMethod::Debt {
        PaymentMethod::Mixed
    } else {
        method
    };
    Ok(Settlement {
        method,
        total,
        rounding,
        paid,
        debt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use PaymentMethod::*;

    #[test]
    fn transfer_converts_to_mixed_after_rounding_decision() {
        let result = settle(Transfer, 1_050_000, 0, 900_000, true).unwrap();
        assert_eq!(
            result,
            Settlement {
                method: Mixed,
                total: 1_050_000,
                rounding: 0,
                paid: 900_000,
                debt: 150_000,
            }
        );
    }

    #[test]
    fn cash_caps_paid_and_debt_ignores_tendered() {
        let cash = settle(Cash, 1_050_000, 0, 2_000_000, false).unwrap();
        assert_eq!(
            (cash.total, cash.paid, cash.debt),
            (1_100_000, 1_100_000, 0)
        );
        let debt = settle(Debt, 1_050_000, 0, 2_000_000, true).unwrap();
        assert_eq!(
            (debt.total, debt.paid, debt.debt),
            (1_100_000, 0, 1_100_000)
        );
    }

    #[test]
    fn validates_debt_shape_limit_and_customer() {
        use SettlementError::*;
        assert_eq!(settle(Transfer, 100_000, 0, 1, true), Err(DebtBelowMinimum));
        assert_eq!(
            settle(Transfer, 120_000, 0, 0, true),
            Err(InvalidDebtIncrement)
        );
        assert_eq!(
            settle(Debt, 1_000_100_000, 0, 0, true),
            Err(DebtAboveMaximum)
        );
        assert_eq!(settle(Debt, 100_000, 0, 0, false), Err(CustomerRequired));
    }
}
