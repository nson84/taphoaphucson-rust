use crate::auth_read::{self, UserIdentity};
use phuc_son_domain::attempt_limiter::{AttemptError, AttemptLimiter};
use rusqlite::Connection;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SESSION_DURATION: Duration = Duration::from_secs(36 * 60 * 60);

#[derive(Default)]
pub(crate) struct Sessions {
    attempts: AttemptLimiter,
    active: HashMap<Uuid, (UserIdentity, Instant)>,
}

#[derive(Debug)]
pub(crate) enum SessionError {
    Attempt(AttemptError),
    Database(rusqlite::Error),
    InvalidInput,
}

impl Sessions {
    pub(crate) fn login(
        &mut self,
        db: &Connection,
        username: &str,
        password: &str,
        now: Instant,
    ) -> Result<Uuid, SessionError> {
        if username.trim().is_empty() || password.trim().is_empty() {
            return Err(SessionError::InvalidInput);
        }
        let mut identity = None;
        self.attempts
            .try_verify(&format!("login:{username}"), now, || {
                identity = auth_read::authenticate(db, username, password)?;
                Ok(identity.is_some())
            })
            .map_err(SessionError::Database)?
            .map_err(SessionError::Attempt)?;
        self.active.retain(|_, (_, expiry)| *expiry > now);
        let token = Uuid::new_v4();
        self.active.insert(
            token,
            (
                identity.ok_or(SessionError::InvalidInput)?,
                now + SESSION_DURATION,
            ),
        );
        Ok(token)
    }

    pub(crate) fn user(&self, token: Uuid, now: Instant) -> Option<&UserIdentity> {
        self.active
            .get(&token)
            .filter(|(_, expiry)| *expiry > now)
            .map(|(identity, _)| identity)
    }

    pub(crate) fn logout(&mut self, token: Uuid) {
        self.active.remove(&token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_enforces_lockout_and_session_expiry() {
        let now = Instant::now();
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        let hash = bcrypt::hash("fixture-password", 4).unwrap();
        db.execute(
            "INSERT INTO users (id, username, password_hash, created_at) VALUES (8, 'fixture', ?1, '2026-01-01')",
            [hash],
        ).unwrap();

        let mut sessions = Sessions::default();
        for _ in 0..5 {
            assert!(matches!(
                sessions.login(&db, "fixture", "wrong", now),
                Err(SessionError::Attempt(AttemptError::Rejected))
            ));
        }
        assert!(matches!(
            sessions.login(&db, "fixture", "fixture-password", now),
            Err(SessionError::Attempt(AttemptError::Locked { .. }))
        ));
        let unlocked = now + Duration::from_secs(60);
        let token = sessions
            .login(&db, "fixture", "fixture-password", unlocked)
            .unwrap();
        assert_eq!(sessions.user(token, unlocked).unwrap().id, 8);
        assert!(sessions.user(token, unlocked + SESSION_DURATION).is_none());
        sessions.logout(token);
        assert!(sessions.user(token, unlocked).is_none());
        drop(db);
        let empty = Connection::open_in_memory().unwrap();
        assert!(
            matches!(sessions.login(&empty, "fixture", "fixture-password", now), Err(SessionError::Database(error)) if error.to_string().contains("no such table"))
        );
    }
}
