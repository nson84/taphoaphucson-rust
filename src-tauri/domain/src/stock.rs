/// Number of base units actually deducted. Sales may exceed available stock.
/// Returns None for an invalid sale quantity.
pub fn deducted(stock: i32, quantity: i32, unit_factor: i32) -> Option<i32> {
    if quantity < 1 {
        return None;
    }
    let requested = i64::from(quantity) * i64::from(unit_factor.max(1));
    Some(i64::from(stock.max(0)).min(requested) as i32)
}

/// Legacy invoices without a deduction snapshot restore the full sold quantity.
pub fn restored_stock(
    current: i32,
    quantity: i32,
    unit_factor: i32,
    stock_deducted: Option<i32>,
) -> Option<i32> {
    let restore = match stock_deducted {
        Some(value) => i64::from(value),
        None => i64::from(quantity) * i64::from(unit_factor.max(1)),
    };
    i32::try_from(i64::from(current) + restore).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_restores_the_actual_deduction_after_oversell() {
        let deducted = deducted(3, 2, 6).unwrap();
        assert_eq!(deducted, 3);
        assert_eq!(restored_stock(0, 2, 6, Some(deducted)), Some(3));
        assert_eq!(restored_stock(0, 2, 6, Some(0)), Some(0));
        assert_eq!(restored_stock(0, 2, 6, None), Some(12));
    }

    #[test]
    fn large_unit_conversion_cannot_wrap_into_negative_stock() {
        assert_eq!(deducted(10, i32::MAX, i32::MAX), Some(10));
        assert_eq!(restored_stock(i32::MAX, 1, 1, Some(1)), None);
    }
}
