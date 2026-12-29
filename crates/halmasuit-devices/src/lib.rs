//! Resolve playback outputs within **one** trusted provider and physical seat.
//!
//! The caller owns login, authorization and media handles. Discovery never
//! activates a route. Keep a [`Token`] with an open or pending handle, scoped
//! to one independently authorized activation. Drop queued samples and close
//! on withdrawal or token mismatch, even when the next address is identical.
//!
//! Providers submit complete inventories in order on one event loop. On a
//! gap, restart or failed scan call [`Resolver::invalidate`] before resync.

#![forbid(unsafe_code)]

use std::sync::Arc;

#[cfg(target_os = "linux")]
pub mod alsa;

/// An eligible sink.
///
/// `I` is a provider-defined preference key, `N` a current
/// address and `C` a witness of uninterrupted connection (e.g. object serial
/// scoped to a graph instance). Equal addresses alone never prove continuity.
#[derive(Debug, PartialEq, Eq)]
pub struct Endpoint<I, N, C> {
    pub identity: Option<I>,
    pub node: N,
    pub connection: C,
    pub profile: Option<String>,
}

/// Persist only the policy. The provider's current default is resolved anew
/// in each snapshot. Missing or ambiguous choices have no implicit fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preference<I> {
    Pinned {
        identity: I,
        profile: Option<String>,
    },
    Default,
    /// For a dedicated service confined to a single eligible output.
    Only,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    Unsynchronized,
    Missing,
    Ambiguous,
    InvalidInventory,
}

/// In-process equality witness for a selection. Even two freshly created
/// resolvers cannot accidentally accept each other's outstanding tokens.
#[derive(Clone, Debug)]
pub struct Token(Arc<()>);

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Token {}

#[derive(Debug)]
pub struct Selection<I, N, C> {
    pub endpoint: Endpoint<I, N, C>,
    pub token: Token,
}

/// Tracks one continuous selection. No handles or authorizations live here.
#[derive(Debug)]
pub struct Resolver<I, N, C> {
    current: Result<Selection<I, N, C>, Unavailable>,
}

impl<I, N, C> Default for Resolver<I, N, C> {
    fn default() -> Self {
        Self {
            current: Err(Unavailable::Unsynchronized),
        }
    }
}

impl<I, N, C> Resolver<I, N, C> {
    pub fn current(&self) -> Result<&Selection<I, N, C>, Unavailable> {
        self.current.as_ref().map_err(|reason| *reason)
    }

    pub fn is_current(&self, token: &Token) -> bool {
        self.current().is_ok_and(|s| s.token == *token)
    }

    pub fn invalidate(&mut self) {
        self.current = Err(Unavailable::Unsynchronized);
    }
}

impl<I: Eq, N: Ord, C: Eq> Resolver<I, N, C> {
    /// Replace the entire inventory. A graph provider supplies the default
    /// node from the same snapshot. A pinned preference ignores that default.
    pub fn reconcile(
        &mut self,
        mut outputs: Vec<Endpoint<I, N, C>>,
        default: Option<&N>,
        preference: &Preference<I>,
    ) -> Result<&Selection<I, N, C>, Unavailable> {
        outputs.sort_unstable_by(|a, b| a.node.cmp(&b.node));
        if outputs.windows(2).any(|pair| pair[0].node == pair[1].node) {
            self.current = Err(Unavailable::InvalidInventory);
        } else {
            let mut matches = outputs.into_iter().filter(|e| match preference {
                Preference::Pinned { identity, .. } => e.identity.as_ref() == Some(identity),
                Preference::Default => Some(&e.node) == default,
                Preference::Only => true,
            });
            self.current = match (matches.next(), matches.next()) {
                (_, Some(_)) => Err(Unavailable::Ambiguous),
                (None, _) => Err(Unavailable::Missing),
                (Some(endpoint), _) => self.select(endpoint, preference),
            };
        }
        self.current()
    }

    fn select(
        &self,
        endpoint: Endpoint<I, N, C>,
        preference: &Preference<I>,
    ) -> Result<Selection<I, N, C>, Unavailable> {
        // Do not use the currently active profile to break an identity tie.
        if let Preference::Pinned {
            profile: Some(profile),
            ..
        } = preference
            && endpoint.profile.as_ref() != Some(profile)
        {
            return Err(Unavailable::Missing);
        }
        let token = self
            .current()
            .ok()
            .filter(|s| s.endpoint == endpoint)
            .map_or_else(|| Token(Arc::new(())), |s| s.token.clone());
        Ok(Selection { endpoint, token })
    }
}

#[cfg(test)]
mod tests;
