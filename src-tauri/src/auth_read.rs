use rusqlite::{Connection, OptionalExtension, Result};

/// Identity returned after password verification. Stored hashes stay private.
#[derive(Debug, PartialEq, Eq)]
pub struct UserIdentity {
    pub id: i64,
    pub username: String,
}

struct Account {
    identity: UserIdentity,
    password_hash: String,
}

fn find_account(db: &Connection, username: &str) -> Result<Option<Account>> {
    db.query_row(
        "SELECT id, username, password_hash FROM users WHERE username = ?1",
        [username],
        |row| {
            Ok(Account {
                identity: UserIdentity {
                    id: row.get(0)?,
                    username: row.get(1)?,
                },
                password_hash: row.get(2)?,
            })
        },
    )
    .optional()
}

/// The caller enforces login validation, throttling, and session issuance.
pub fn authenticate(
    db: &Connection,
    username: &str,
    password: &str,
) -> Result<Option<UserIdentity>> {
    Ok(find_account(db, username)?
        .filter(|account| verify_hash(password, &account.password_hash))
        .map(|account| account.identity))
}

/// The caller obtains the user ID from an authenticated session and enforces PIN throttling.
#[cfg(test)]
pub fn verify_pin(db: &Connection, user_id: i64, pin: &str) -> Result<bool> {
    let pin_hash: Option<Option<String>> = db
        .query_row(
            "SELECT pin_hash FROM users WHERE id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(pin_hash
        .flatten()
        .is_some_and(|hash| verify_hash(pin, &hash)))
}

fn verify_hash(input: &str, hash: &str) -> bool {
    // Spring's BCryptPasswordEncoder stores the BCrypt value directly.
    bcrypt::verify(input, hash).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    // Generated for fake credentials with Spring Security Crypto 7.0.0.
    const PASSWORD_HASH: &str = "$2a$04$abcdefghijklmnopqrstuuaZf9UhUOeiJ9RKnNYBtYBQXz0gf0p1a";
    const PIN_HASH: &str = "$2a$04$abcdefghijklmnopqrstuuoAje8vb5BFbTMHlNI/HSXltchtPtBwm";

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO users (id, username, password_hash, pin_hash, created_at)
             VALUES (7, 'migration-fixture', ?1, ?2, '2026-11-27')",
            params![PASSWORD_HASH, PIN_HASH],
        )
        .unwrap();
        db
    }

    #[test]
    fn accepts_spring_bcrypt_password_and_returns_only_identity() {
        let db = fixture();
        assert_eq!(
            authenticate(&db, "migration-fixture", "Mật khẩu thử").unwrap(),
            Some(UserIdentity {
                id: 7,
                username: "migration-fixture".into()
            })
        );
        assert!(authenticate(&db, "migration-fixture", "wrong")
            .unwrap()
            .is_none());
        assert!(authenticate(&db, "missing", "Mật khẩu thử")
            .unwrap()
            .is_none());
    }

    #[test]
    fn accepts_spring_bcrypt_pin_and_rejects_missing_or_malformed_pin_hash() {
        let db = fixture();
        assert!(verify_pin(&db, 7, "0391").unwrap());
        assert!(!verify_pin(&db, 7, "391").unwrap());
        assert!(!verify_pin(&db, 8, "0391").unwrap());
        db.execute("UPDATE users SET pin_hash = NULL WHERE id = 7", [])
            .unwrap();
        assert!(!verify_pin(&db, 7, "0391").unwrap());
        db.execute("UPDATE users SET pin_hash = 'malformed' WHERE id = 7", [])
            .unwrap();
        assert!(!verify_pin(&db, 7, "0391").unwrap());
    }
}
