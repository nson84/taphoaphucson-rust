use rusqlite::{params, Connection, Transaction, TransactionBehavior};

#[derive(Clone, Copy)]
pub(crate) enum DebtType {
    Personal,
    Company,
}

/// The caller supplies timestamps validated against the store's local calendar.
/// Amount is stored in hundredths of a đồng.
pub(crate) struct Request<'a> {
    pub debt_type: DebtType,
    pub customer_name: &'a str,
    pub parent_name: Option<&'a str>,
    pub picker_name: &'a str,
    pub amount: i64,
    pub product_note: Option<&'a str>,
    pub occurred_at: &'a str,
    pub recorded_at: &'a str,
}

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    InvalidCustomer,
    InvalidParent,
    InvalidPicker,
    InvalidAmount,
    InvalidProductNote,
    NotFound,
    AlreadyPaid,
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

fn validate(request: &Request<'_>, amount_step: i64) -> Result<String, Error> {
    let customer_name = normalize(request.customer_name);
    if customer_name.is_empty() || too_long(request.customer_name, 80) {
        return Err(Error::InvalidCustomer);
    }
    if request.parent_name.is_some_and(|name| too_long(name, 80)) {
        return Err(Error::InvalidParent);
    }
    if request.picker_name.trim().is_empty() || too_long(request.picker_name, 80) {
        return Err(Error::InvalidPicker);
    }
    if !(100_000..=1_000_000_000).contains(&request.amount) || request.amount % amount_step != 0 {
        return Err(Error::InvalidAmount);
    }
    if request
        .product_note
        .is_some_and(|note| too_long(note, 2000))
    {
        return Err(Error::InvalidProductNote);
    }
    Ok(customer_name)
}

pub(crate) fn create(db: &mut Connection, request: Request<'_>) -> Result<(i64, i64), Error> {
    let customer_name = validate(&request, 50_000)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let customer_id = resolve_customer(
        &tx,
        request.debt_type,
        request.parent_name,
        request.recorded_at,
        &customer_name,
        None,
    )?;
    tx.execute(
        "INSERT INTO debts (customer_id, debt_type, amount, product_note, picker_name,
         occurred_at, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            customer_id,
            match request.debt_type {
                DebtType::Personal => "PERSONAL",
                DebtType::Company => "COMPANY",
            },
            request.amount,
            request.product_note.and_then(trim_to_null),
            trim_to_null(request.picker_name),
            request.occurred_at,
            request.recorded_at,
        ],
    )?;
    let id = tx.last_insert_rowid();
    // A newly created unpaid debt has a strictly positive amount.
    tx.execute(
        "UPDATE customers SET trashed_at = NULL, updated_at = ?1
         WHERE id = ?2 AND trashed_at IS NOT NULL",
        params![request.recorded_at, customer_id],
    )?;
    tx.commit()?;
    Ok((id, customer_id))
}

pub(crate) fn update(
    db: &mut Connection,
    id: i64,
    request: Request<'_>,
) -> Result<crate::debt_read::Debt, Error> {
    let name = validate(&request, 100_000)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = crate::debt_read::get(&tx, id)?.ok_or(Error::NotFound)?;
    if existing.paid {
        return Err(Error::AlreadyPaid);
    }
    let customer_id = if matches!(request.debt_type, DebtType::Company)
        && normalize(&existing.customer_name) == name
    {
        let parent = normalize_parent(request.parent_name);
        tx.execute(
            "UPDATE customers SET name = ?1, parent_name = ?2, updated_at = ?3
             WHERE id = ?4 AND (name IS NOT ?1 OR parent_name IS NOT ?2)",
            params![name, parent, request.recorded_at, existing.customer_id],
        )?;
        existing.customer_id
    } else {
        resolve_customer(
            &tx,
            request.debt_type,
            request.parent_name,
            request.recorded_at,
            &name,
            None,
        )?
    };
    let debt_type = match request.debt_type {
        DebtType::Personal => "PERSONAL",
        DebtType::Company => "COMPANY",
    };
    tx.execute(
        "UPDATE debts SET customer_id = ?1, debt_type = ?2, amount = ?3, product_note = ?4,
         customer_note = NULL, picker_name = ?5, occurred_at = ?6, updated_at = ?7 WHERE id = ?8",
        params![
            customer_id,
            debt_type,
            request.amount,
            request.product_note.and_then(trim_to_null),
            trim_to_null(request.picker_name),
            request.occurred_at,
            request.recorded_at,
            id
        ],
    )?;
    let updated = crate::debt_read::get(&tx, id)?.ok_or(Error::NotFound)?;
    tx.commit()?;
    Ok(updated)
}

fn too_long(text: &str, limit: usize) -> bool {
    text.encode_utf16().count() > limit
}

fn trim_to_null(value: &str) -> Option<&str> {
    let value = value.trim_matches(|c: char| c <= ' ');
    (!value.is_empty()).then_some(value)
}

pub(crate) fn normalize(value: &str) -> String {
    // Java's String.trim and default `\s` do not treat all Unicode spaces alike.
    value
        .trim_matches(|c: char| c <= ' ')
        .split(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_parent(value: Option<&str>) -> Option<String> {
    let parent = normalize(value.unwrap_or_default());
    if parent.is_empty() {
        return None;
    }
    const HEADS: &[&str] = &[
        "Nhân viên công ty",
        "Chủ công ty",
        "Dâu / Rể",
        "Dâu/Rể",
        "Ông bà",
        "Cô chú",
        "Cậu mợ",
        "Bố mẹ",
        "Xưởng",
        "Ông",
        "Bà",
        "Cô",
        "Chú",
        "Cậu",
        "Mợ",
        "Dì",
        "Bác",
        "Anh",
        "Chị",
        "Cháu",
        "Dâu",
        "Rể",
    ];
    let mut remainder = parent.as_str();
    let mut head = None;
    for _ in 0..8 {
        let (prefix, next) = match remainder.split_once(':') {
            Some((prefix, rest)) if !rest.is_empty() => (prefix, rest.trim()),
            _ => (remainder, ""),
        };
        let Some(found) = HEADS
            .iter()
            .copied()
            .find(|known| known.to_lowercase() == prefix.to_lowercase())
        else {
            break;
        };
        head = Some(found);
        remainder = next;
    }
    Some(match head {
        Some(head) if remainder.is_empty() => head.to_owned(),
        Some(head) => format!("{head}: {remainder}"),
        None => parent,
    })
}

fn parent_key(value: Option<&str>) -> String {
    normalize_parent(value).unwrap_or_default().to_lowercase()
}

fn company_parent(value: Option<&str>) -> bool {
    let key = parent_key(value).replace(':', "");
    let key = key.trim();
    key.is_empty()
        || ["chủ công ty", "nhân viên công ty"].iter().any(|role| {
            key.strip_prefix(role)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(' '))
        })
}

struct Customer {
    id: i64,
    name: String,
    parent: Option<String>,
    note: Option<String>,
}

pub(crate) fn resolve_customer(
    tx: &Transaction<'_>,
    debt_type: DebtType,
    parent_name: Option<&str>,
    recorded_at: &str,
    name: &str,
    note: Option<&str>,
) -> rusqlite::Result<i64> {
    let parent = normalize_parent(parent_name);
    let name_key = name.to_lowercase();
    let mut matches = Vec::new();
    let mut statement =
        tx.prepare("SELECT id, name, parent_name, note FROM customers ORDER BY id")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let existing_name: String = row.get(1)?;
        // MySQL compares LOWER(TRIM(name)) under its table collation. Rust compares
        // Unicode lowercase here, which must be checked against the imported catalog.
        if existing_name.trim_matches(' ').to_lowercase() != name_key {
            continue;
        }
        let customer = Customer {
            id: row.get(0)?,
            name: existing_name,
            parent: row.get(2)?,
            note: row.get(3)?,
        };
        let eligible = match debt_type {
            DebtType::Personal => parent_key(customer.parent.as_deref()) == parent_key(parent.as_deref()),
            DebtType::Company => company_parent(customer.parent.as_deref()) || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM debts WHERE customer_id = ?1 AND debt_type = 'COMPANY')",
                [customer.id], |row| row.get(0),
            )?,
        };
        if eligible {
            matches.push(customer);
            if matches!(debt_type, DebtType::Company) {
                break;
            }
        }
    }
    let mut matches = matches.into_iter();
    let Some(mut primary) = matches.next() else {
        tx.execute(
            "INSERT INTO customers (name, parent_name, note, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![name, parent, note, recorded_at],
        )?;
        return Ok(tx.last_insert_rowid());
    };
    let display_name = match debt_type {
        DebtType::Personal => name.to_owned(),
        DebtType::Company => normalize(&primary.name),
    };
    let previous_note = primary.note.clone();
    if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
        primary.note = Some(note.to_owned());
    }
    for duplicate in matches {
        move_customer_links(tx, primary.id, duplicate.id, recorded_at)?;
        if primary
            .note
            .as_deref()
            .is_none_or(|note| note.trim().is_empty())
        {
            if let Some(note) = duplicate.note.filter(|note| !note.trim().is_empty()) {
                primary.note = Some(note);
            }
        }
        tx.execute("DELETE FROM customers WHERE id = ?1", [duplicate.id])?;
    }
    if display_name != primary.name || parent != primary.parent || primary.note != previous_note {
        tx.execute(
            "UPDATE customers SET name = ?1, parent_name = ?2, note = ?3, updated_at = ?4 WHERE id = ?5",
            params![display_name, parent, primary.note, recorded_at, primary.id],
        )?;
    }
    Ok(primary.id)
}

fn move_customer_links(
    tx: &Transaction<'_>,
    primary: i64,
    duplicate: i64,
    at: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE debts SET customer_id = ?1, updated_at = ?2 WHERE customer_id = ?3",
        params![primary, at, duplicate],
    )?;
    tx.execute(
        "UPDATE debt_qr_payments SET customer_id = ?1 WHERE customer_id = ?2",
        params![primary, duplicate],
    )?;
    tx.execute(
        "UPDATE sales SET customer_id = ?1, updated_at = ?2 WHERE customer_id = ?3",
        params![primary, at, duplicate],
    )?;
    Ok(())
}

pub(crate) fn merge_customers(
    tx: &Transaction<'_>,
    edited_id: i64,
    at: &str,
) -> rusqlite::Result<i64> {
    let mut groups = std::collections::BTreeMap::<(String, String), Vec<Customer>>::new();
    {
        let mut select =
            tx.prepare("SELECT id, name, parent_name, note FROM customers ORDER BY id")?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let key = normalize(&name).to_lowercase();
            if !key.is_empty() {
                let parent: Option<String> = row.get(2)?;
                groups
                    .entry((key, parent_key(parent.as_deref())))
                    .or_default()
                    .push(Customer {
                        id: row.get(0)?,
                        name,
                        parent,
                        note: row.get(3)?,
                    });
            }
        }
    }
    let mut saved = edited_id;
    for group in groups.into_values().filter(|group| group.len() > 1) {
        let mut customers = group.into_iter();
        let mut primary = customers.next().expect("group contains duplicates");
        let parent = normalize_parent(primary.parent.as_deref());
        let previous_note = primary.note.clone();
        for duplicate in customers {
            move_customer_links(tx, primary.id, duplicate.id, at)?;
            if primary
                .note
                .as_deref()
                .is_none_or(|note| note.trim().is_empty())
            {
                if let Some(note) = duplicate.note.filter(|note| !note.trim().is_empty()) {
                    primary.note = Some(note);
                }
            }
            tx.execute("DELETE FROM customers WHERE id = ?1", [duplicate.id])?;
            if duplicate.id == edited_id {
                saved = primary.id;
            }
        }
        if previous_note != primary.note || parent != primary.parent {
            tx.execute(
                "UPDATE customers SET parent_name = ?1, note = ?2, updated_at = ?3 WHERE id = ?4",
                params![parent, primary.note, at, primary.id],
            )?;
        }
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-01-01T10:00:00";

    fn request() -> Request<'static> {
        Request {
            debt_type: DebtType::Personal,
            customer_name: "  Sơn   Nguyễn ",
            parent_name: Some(" Xưởng: Xưởng: Kính "),
            picker_name: " Người lấy ",
            amount: 150_000,
            product_note: Some(" hàng thử "),
            occurred_at: NOW,
            recorded_at: NOW,
        }
    }

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db
    }

    #[test]
    fn editing_company_debt_keeps_customer_and_rejects_paid_or_wrong_step() {
        let mut db = db();
        let (id, customer_id) = create(
            &mut db,
            Request {
                debt_type: DebtType::Company,
                ..request()
            },
        )
        .unwrap();
        assert!(matches!(
            update(&mut db, id, request()),
            Err(Error::InvalidAmount)
        ));
        let edited = update(
            &mut db,
            id,
            Request {
                debt_type: DebtType::Company,
                parent_name: Some("Chủ: Hà"),
                amount: 200_000,
                ..request()
            },
        )
        .unwrap();
        assert_eq!(edited.customer_id, customer_id);
        assert_eq!(edited.parent_name.as_deref(), Some("Chủ: Hà"));
        assert_eq!(edited.amount, 200_000);
        db.execute("UPDATE debts SET paid=1 WHERE id=?1", [id])
            .unwrap();
        assert!(matches!(
            update(
                &mut db,
                id,
                Request {
                    amount: 300_000,
                    ..request()
                }
            ),
            Err(Error::AlreadyPaid)
        ));
        assert_eq!(
            crate::debt_read::get(&db, id).unwrap().unwrap().amount,
            200_000
        );
    }

    #[test]
    fn direct_debt_round_trip_preserves_personal_identity_and_fields() {
        let mut db = db();
        let (id, customer) = create(&mut db, request()).unwrap();
        let (_, same) = create(
            &mut db,
            Request {
                customer_name: "sƠn Nguyễn",
                ..request()
            },
        )
        .unwrap();
        let (_, different) = create(
            &mut db,
            Request {
                parent_name: Some("Xưởng: Khác"),
                ..request()
            },
        )
        .unwrap();
        assert_eq!(customer, same);
        assert_ne!(customer, different);
        let fields: (String, String, String, String, i64, i64, bool, String) = db
            .query_row(
                "SELECT c.name, c.parent_name, d.picker_name, d.product_note, d.amount, d.paid,
             d.sale_id IS NULL AND d.customer_note IS NULL, d.occurred_at
             FROM debts d JOIN customers c ON c.id = d.customer_id WHERE d.id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            fields,
            (
                "sƠn Nguyễn".into(),
                "Xưởng: Kính".into(),
                "Người lấy".into(),
                "hàng thử".into(),
                150_000,
                0,
                true,
                NOW.into()
            )
        );
    }

    #[test]
    fn company_reuses_identity_by_name_but_not_a_person_with_parent_reference() {
        let mut db = db();
        let (_, person) = create(&mut db, request()).unwrap();
        let (_, company) = create(
            &mut db,
            Request {
                debt_type: DebtType::Company,
                parent_name: Some("Chủ công ty"),
                ..request()
            },
        )
        .unwrap();
        let (_, changed_role) = create(
            &mut db,
            Request {
                debt_type: DebtType::Company,
                parent_name: Some("Nhân viên công ty: An"),
                ..request()
            },
        )
        .unwrap();
        assert_ne!(company, person);
        assert_eq!(company, changed_role);
        let role: String = db
            .query_row(
                "SELECT parent_name FROM customers WHERE id = ?1",
                [company],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(role, "Nhân viên công ty: An");
    }

    #[test]
    fn transplants_duplicate_customer_links_before_delete_and_untrashes_primary() {
        let mut db = db();
        let (_, primary) = create(&mut db, request()).unwrap();
        db.execute_batch(
            "UPDATE customers SET trashed_at = '2026-01-01' WHERE id = 1;
             INSERT INTO customers (id, name, parent_name, note, created_at, updated_at)
             VALUES (2, 'Sơn Nguyễn', 'Xưởng: Kính', 'Ghi chú', '2026-01-01', '2026-01-01');
             INSERT INTO debts (customer_id, amount, occurred_at, created_at, updated_at)
             VALUES (2, 100000, '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO sales (code, customer_id, payment_method, total_amount, paid_amount,
                 occurred_at, created_at, updated_at)
             VALUES ('HD02', 2, 'TRANSFER', 100000, 100000, '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO debt_qr_payments (customer_id, amount, code, transfer_content,
                 qr_image_url, status, created_at)
             VALUES (2, 100000, 'QR02', 'FIXTURE', 'fixture', 'PENDING', '2026-01-01');",
        ).unwrap();
        assert_eq!(create(&mut db, request()).unwrap().1, primary);
        let preserved: (i64, i64, i64, bool, String) = db
            .query_row(
                "SELECT (SELECT count(*) FROM debts WHERE customer_id = c.id),
             (SELECT customer_id FROM sales WHERE code = 'HD02'),
             (SELECT customer_id FROM debt_qr_payments WHERE code = 'QR02'),
             c.trashed_at IS NULL, c.note FROM customers c WHERE c.id = ?1",
                [primary],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(preserved, (3, primary, primary, true, "Ghi chú".into()));
        assert_eq!(
            db.query_row("SELECT count(*) FROM customers", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn invalid_amount_and_late_insert_failure_do_not_create_customers() {
        let mut db = db();
        assert!(matches!(
            create(
                &mut db,
                Request {
                    amount: 120_000,
                    ..request()
                }
            ),
            Err(Error::InvalidAmount)
        ));
        db.execute_batch(
            "CREATE TRIGGER reject_debt BEFORE INSERT ON debts
             BEGIN SELECT RAISE(ABORT, 'fixture debt failure'); END;",
        )
        .unwrap();
        assert!(
            matches!(create(&mut db, request()), Err(Error::Database(error)) if error.to_string().contains("fixture debt failure"))
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM customers", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
