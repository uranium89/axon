//! Linux trusted-local capability, not account authentication, token signing,
//! TLS or a production identity provider. No token in URLs, headers or logs.
//! The trusted host must mint/deliver each opaque ticket out of band,
//! scope this gate to exactly one authority, and serialize revocation with
//! application dispatch. Do not expose issue() to the network.
use axon_platform::ContentHash;
use rustix::rand::{getrandom, GetRandomFlags};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TICKET_BYTES: usize = 64;
const MAX_ATTEMPTS: u8 = 8;
const MAX_TICKET_LIFE: Duration = Duration::from_secs(120);
const MAX_GRANT_LIFE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    Limit,
    Entropy,
    Denied,
}

/// Secret: no Debug, Clone, serialization or Display implementation.
/// Only the explicitly authorized local handoff may read these bytes.
pub struct Ticket(String);
impl Ticket {
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// Opaque connection-local grant, not transferable across gate instances.
pub struct Grant(Arc<()>);

struct Offer {
    digest: ContentHash,
    expires: Instant,
    grant_life: Duration,
    attempts: u8,
}

struct Active {
    identity: Arc<()>,
    expires: Instant,
}

#[derive(Default)]
pub struct LocalAuth {
    offer: Option<Offer>,
    active: Option<Active>,
}

fn fresh() -> Result<Ticket, AuthError> {
    let mut bytes = [0_u8; 32];
    let mut filled = 0;
    // Linux kernel CSPRNG, no timestamp/PID fallback and no indefinite
    // early-boot blocking. Handle partial reads and EINTR with a finite bound.
    for _ in 0..64 {
        match getrandom(&mut bytes[filled..], GetRandomFlags::NONBLOCK) {
            Ok(0) => return Err(AuthError::Entropy),
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(AuthError::Entropy),
        }
        if filled == bytes.len() {
            // from_bytes + to_hex is encoding only, NOT a source of entropy.
            return Ok(Ticket(ContentHash::from_bytes(bytes).to_hex()));
        }
    }
    Err(AuthError::Entropy)
}

fn valid_wire(ticket: &[u8]) -> bool {
    ticket.len() == TICKET_BYTES
        && ticket
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

fn matches_digest(candidate: &[u8], expected: ContentHash) -> bool {
    let candidate = ContentHash::compute(candidate);
    // Compare all 32 digest bytes, not a secret-dependent early-return
    // prefix comparison. This is not an audited timing guarantee; the
    // secret is high-entropy and the number of guesses is bounded.
    candidate
        .as_bytes()
        .iter()
        .zip(expected.as_bytes())
        .fold(0, |diff, (a, b)| diff | (a ^ b))
        == 0
}

impl LocalAuth {
    /// Owner-only. Replaces any outstanding ticket and revokes any prior
    /// connection. Entropy failure leaves no active grant or ticket.
    pub fn issue(
        &mut self,
        ticket_life: Duration,
        grant_life: Duration,
    ) -> Result<Ticket, AuthError> {
        self.issue_at(Instant::now(), ticket_life, grant_life)
    }

    fn issue_at(
        &mut self,
        now: Instant,
        ticket_life: Duration,
        grant_life: Duration,
    ) -> Result<Ticket, AuthError> {
        if ticket_life.is_zero()
            || ticket_life > MAX_TICKET_LIFE
            || grant_life.is_zero()
            || grant_life > MAX_GRANT_LIFE
        {
            return Err(AuthError::Limit);
        }
        self.revoke();
        let expires = now.checked_add(ticket_life).ok_or(AuthError::Limit)?;
        let ticket = fresh()?;
        self.offer = Some(Offer {
            digest: ContentHash::compute(ticket.as_bytes()),
            expires,
            grant_life,
            attempts: MAX_ATTEMPTS,
        });
        Ok(ticket)
    }

    /// Consume only an exact, unexpired ticket. All denials have the same
    /// public class, and every malformed/wrong attempt consumes the budget.
    pub fn admit(&mut self, ticket: &[u8]) -> Result<Grant, AuthError> {
        self.admit_at(Instant::now(), ticket)
    }

    fn admit_at(&mut self, now: Instant, ticket: &[u8]) -> Result<Grant, AuthError> {
        let Some(offer) = self.offer.as_mut() else {
            return Err(AuthError::Denied);
        };
        if now >= offer.expires || offer.attempts == 0 {
            self.offer = None;
            return Err(AuthError::Denied);
        }
        if !valid_wire(ticket) || !matches_digest(ticket, offer.digest) {
            offer.attempts -= 1;
            if offer.attempts == 0 {
                self.offer = None;
            }
            return Err(AuthError::Denied);
        }
        let offer = self.offer.take().ok_or(AuthError::Denied)?;
        let expires = now.checked_add(offer.grant_life).ok_or(AuthError::Denied)?;
        let identity = Arc::new(());
        self.active = Some(Active {
            identity: identity.clone(),
            expires,
        });
        Ok(Grant(identity))
    }

    /// Check immediately before each authority operation under the same
    /// serialization boundary as issue/revoke; never promote a wire identity.
    pub fn valid(&self, grant: &Grant) -> bool {
        self.valid_at(Instant::now(), grant)
    }

    fn valid_at(&self, now: Instant, grant: &Grant) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| now < active.expires && Arc::ptr_eq(&active.identity, &grant.0))
    }

    pub fn revoke(&mut self) {
        self.offer = None;
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TTL: Duration = Duration::from_secs(1);

    #[test]
    fn kernel_tickets_unique_and_single_use() {
        let mut gate = LocalAuth::default();
        let one = gate.issue(TTL, TTL).unwrap();
        let two = gate.issue(TTL, TTL).unwrap();
        assert!(valid_wire(one.as_bytes()) && valid_wire(two.as_bytes()));
        assert!(one.as_bytes() != two.as_bytes());
        assert!(gate.admit(one.as_bytes()).is_err());
        let grant = gate.admit(two.as_bytes()).unwrap();
        assert!(gate.valid(&grant));
        assert!(gate.admit(two.as_bytes()).is_err());
        let mut other = LocalAuth::default();
        let other_token = other.issue(TTL, TTL).unwrap();
        let other_grant = other.admit(other_token.as_bytes()).unwrap();
        assert!(!other.valid(&grant) && !gate.valid(&other_grant));
        gate.revoke();
        assert!(!gate.valid(&grant));
    }

    #[test]
    fn exact_expiry_limits_and_attempt_budget() {
        let mut gate = LocalAuth::default();
        let now = Instant::now();
        assert!(gate.issue_at(now, Duration::ZERO, TTL).is_err());
        assert!(gate.issue_at(now, TTL, MAX_GRANT_LIFE + TTL).is_err());
        let token = gate.issue_at(now, TTL, TTL).unwrap();
        for _ in 0..MAX_ATTEMPTS {
            assert!(gate.admit_at(now, b"bad").is_err());
        }
        assert!(gate.admit_at(now, token.as_bytes()).is_err());
        let token = gate.issue_at(now, TTL, TTL).unwrap();
        assert!(gate.admit_at(now + TTL, token.as_bytes()).is_err());
        let token = gate.issue_at(now, TTL, TTL).unwrap();
        let grant = gate.admit_at(now, token.as_bytes()).unwrap();
        assert!(gate.valid_at(now, &grant));
        assert!(!gate.valid_at(now + TTL, &grant));
        gate.issue_at(now, TTL, TTL).unwrap();
        assert!(!gate.valid_at(now, &grant));
    }
}
