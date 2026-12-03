use crate::preview_ipc::PreviewState;
use chrono::NaiveDate;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::BTreeMap;
use tauri::State;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaleReportView {
    revenue: String,
    cost: String,
    profit: String,
    sale_count: i64,
    debt_total: String,
    revenue_by_payment_method: BTreeMap<String, String>,
    by_day: Vec<DailyRow>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DailyRow {
    date: String,
    revenue: String,
    cost: String,
    profit: String,
    sale_count: i64,
}

#[derive(Default)]
struct Totals {
    revenue: i128,
    cost: i128,
    sale_count: i64,
}

impl Totals {
    fn add(&mut self, revenue: i128, cost: i128) {
        self.revenue += revenue;
        self.cost += cost;
        self.sale_count += 1;
    }
}

#[tauri::command]
pub(crate) async fn preview_sale_report(
    state: State<'_, PreviewState>,
    token: String,
    from: String,
    to: String,
) -> Result<SaleReportView, String> {
    state.with_session(&token, |db| report(db, &from, &to))
}

fn report(db: &Connection, from: &str, to: &str) -> Result<SaleReportView, String> {
    if from.is_empty() || to.is_empty() {
        return Err("from và to là bắt buộc (yyyy-MM-dd)".into());
    }
    let parse = |value| {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map_err(|_| "Ngày báo cáo không hợp lệ (yyyy-MM-dd)".to_string())
    };
    let (from, to) = (parse(from)?, parse(to)?);
    if to < from {
        return Err("to phải >= from".into());
    }
    let to_exclusive = to
        .succ_opt()
        .ok_or_else(|| "Ngày kết thúc không hợp lệ".to_string())?;
    let boundary = |date: NaiveDate| date.format("%Y-%m-%dT00:00:00").to_string();
    aggregate(db, &boundary(from), &boundary(to_exclusive))
        .map_err(|_| "Không thể đọc báo cáo bán hàng".into())
}

fn aggregate(db: &Connection, from: &str, to_exclusive: &str) -> rusqlite::Result<SaleReportView> {
    let mut statement = db.prepare(
        "SELECT substr(occurred_at, 1, 10), payment_method, total_amount, cost_total, debt_amount
         FROM sales
         WHERE cancelled_at IS NULL AND occurred_at >= ?1 AND occurred_at < ?2",
    )?;
    let mut rows = statement.query(params![from, to_exclusive])?;
    let mut totals = Totals::default();
    let mut debt_total = 0i128;
    let mut by_method = BTreeMap::<String, i128>::new();
    let mut by_day = BTreeMap::<String, Totals>::new();

    // Stream one indexed date range. i128 holds the exact sum of signed i64
    // amounts even when the report total exceeds SQLite's integer SUM range.
    while let Some(row) = rows.next()? {
        let date: String = row.get(0)?;
        let method: String = row.get(1)?;
        let revenue = i128::from(row.get::<_, i64>(2)?);
        let cost = i128::from(row.get::<_, i64>(3)?);
        debt_total += i128::from(row.get::<_, i64>(4)?);
        totals.add(revenue, cost);
        *by_method.entry(method).or_default() += revenue;
        by_day.entry(date).or_default().add(revenue, cost);
    }

    Ok(SaleReportView {
        revenue: as_dong(totals.revenue),
        cost: as_dong(totals.cost),
        profit: as_dong(totals.revenue - totals.cost),
        sale_count: totals.sale_count,
        debt_total: as_dong(debt_total),
        revenue_by_payment_method: by_method
            .into_iter()
            .map(|(method, amount)| (method, as_dong(amount)))
            .collect(),
        by_day: by_day
            .into_iter()
            .map(|(date, day)| DailyRow {
                date,
                revenue: as_dong(day.revenue),
                cost: as_dong(day.cost),
                profit: as_dong(day.revenue - day.cost),
                sale_count: day.sale_count,
            })
            .collect(),
    })
}

fn as_dong(amount: i128) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    let absolute = amount.unsigned_abs();
    format!("{sign}{}.{:02}", absolute / 100, absolute % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO sales (code, payment_method, total_amount, cost_total, paid_amount, debt_amount,
                                occurred_at, cancelled_at, created_at, updated_at)
             VALUES
               ('NEXT', 'CASH', 100000, 200000, 100000, 0, '2027-01-01T00:00:00', NULL, '2027-01-01', '2027-01-01'),
               ('CANCEL', 'CASH', 800000, 500000, 800000, 0, '2026-12-01T12:00:00',
                '2026-12-01T13:00:00', '2026-12-01', '2026-12-01'),
               ('DEBT', 'DEBT', 100000, 40000, 0, 100000, '2026-12-02T23:59:59.999', NULL, '2026-12-02', '2026-12-02'),
               ('CASH', 'CASH', 60000, 50000, 60000, 0, '2026-12-02T00:00:00', NULL, '2026-12-02', '2026-12-02'),
               ('NOV', 'TRANSFER', 90000, 40000, 65000, 25000, '2026-11-01T12:00:00', NULL, '2026-11-01', '2026-11-01');",
        )
        .unwrap();
        db
    }

    #[test]
    fn report_range_supports_day_month_and_year_views_with_daily_groups() {
        let db = fixture();
        let day = report(&db, "2026-12-02", "2026-12-02").unwrap();
        assert_eq!(
            (day.revenue.as_str(), day.cost.as_str(), day.profit.as_str()),
            ("1600.00", "900.00", "700.00")
        );
        assert_eq!((day.sale_count, day.by_day[0].sale_count), (2, 2));
        assert_eq!(day.by_day[0].date, "2026-12-02");
        assert_eq!(day.debt_total, "1000.00");
        assert_eq!(day.revenue_by_payment_method["CASH"], "600.00");
        assert_eq!(day.revenue_by_payment_method["DEBT"], "1000.00");
        let month = report(&db, "2026-12-01", "2026-12-31").unwrap();
        assert_eq!(
            (month.sale_count, month.by_day.len(), month.revenue.as_str()),
            (2, 1, "1600.00")
        );
        let year = report(&db, "2026-01-01", "2026-12-31").unwrap();
        assert_eq!(
            (year.sale_count, year.by_day.len(), year.revenue.as_str()),
            (3, 2, "2500.00")
        );
        assert_eq!(year.by_day[0].date, "2026-11-01");
        assert_eq!(year.by_day[1].date, "2026-12-02");
        assert_eq!(year.debt_total, "1250.00");
        assert_eq!(
            report(&db, "2027-01-01", "2027-01-01").unwrap().profit,
            "-1000.00"
        );
    }

    #[test]
    fn exact_sum_exceeds_i64_and_reports_empty_ranges_as_zero() {
        let db = fixture();
        db.execute_batch(
            "INSERT INTO sales (code, payment_method, total_amount, cost_total, paid_amount,
                                occurred_at, created_at, updated_at)
             VALUES
               ('EXACT-1', 'CASH', 9223372036854775807, 1, 0, '2026-10-01T00:00:00', '2026-10-01', '2026-10-01'),
               ('EXACT-2', 'CASH', 9223372036854775807, 1, 0, '2026-10-01T00:00:00', '2026-10-01', '2026-10-01');",
        )
        .unwrap();
        let large = report(&db, "2026-10-01", "2026-10-01").unwrap();
        assert_eq!(large.revenue, "184467440737095516.14");
        assert_eq!(large.profit, "184467440737095516.12");
        let empty = report(&db, "2025-01-01", "2025-01-01").unwrap();
        assert_eq!((empty.revenue.as_str(), empty.sale_count), ("0.00", 0));
        assert!(empty.by_day.is_empty() && empty.revenue_by_payment_method.is_empty());
        assert!(report(&db, "2026-12-31", "2026-01-01").is_err());
        assert!(report(&db, "2026-02-29", "2026-02-29").is_err());
    }
}
