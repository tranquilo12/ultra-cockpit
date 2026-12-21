//! Values that the four capabilities return.

use std::fmt;

use reqwest::Url;
use ultra_domain::{HardwareSpecKey, MilliCu};
use uuid::Uuid;

use crate::error::ProviderError;
use crate::secret::SecretProxyToken;

/// One `ccu-info` reading. The balance rounds down and the rate rounds up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageReading {
    pub balance_mcu: MilliCu,
    pub rate_mcu_h: MilliCu,
    pub assignments_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// Provider text, for example `SUBSCRIPTION_TIER_PRO_PLUS`.
    pub tier: String,
    /// The tier without the `SUBSCRIPTION_TIER_` prefix.
    pub display_tier: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSpecOption {
    pub key: HardwareSpecKey,
    /// The provider lists the specification as eligible. This does not confirm capacity.
    pub eligible: bool,
}

/// A runtime without its connection information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeResource {
    pub name: String,
    pub spec: HardwareSpecKey,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRequest {
    /// Idempotency key. It must be a version 4 UUID.
    pub request_id: Uuid,
    /// `uc-` and 32 lowercase hexadecimal digits.
    pub runtime_id: String,
    pub spec: HardwareSpecKey,
    /// Pinned Colab runtime image version (for example `2026.10`). Must be non-empty.
    pub version: String,
}

/// What is known after a create request left this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    OperationStarted {
        operation_name: String,
        runtime_name: String,
    },
    ImmediateRuntime(RuntimeResource),
    /// A runtime with this ID exists. An earlier attempt can have created it.
    AlreadyExists,
    /// The provider refused the request and created nothing. `reason` is an RPC status name.
    DefiniteNonCreatingRefusal {
        status: u16,
        reason: String,
    },
    /// A runtime can exist. Reconcile before you release the reservation.
    Ambiguous {
        /// A description that this crate wrote. It holds no text of the reply.
        reason: String,
        http_status: Option<u16>,
        /// An RPC status name of the reply, if it had a known one.
        rpc_status: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationState {
    Pending,
    Succeeded(Option<RuntimeResource>),
    Failed { code: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The provider accepted the delete. This does not prove that the runtime stopped.
    Accepted { operation_name: Option<String> },
    /// The provider knows no such runtime. No acceptance of this delete was observed.
    NotFoundAcceptanceUnobserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    /// The direct read found nothing and the complete inventory omits the name.
    Absent,
    Present,
    /// A read failed. Absence is not proven.
    Incomplete,
}

/// The combined read of one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCheck {
    pub verified_subject_id: String,
    pub verified_email_hash: Option<String>,
    pub usage: Result<UsageReading, ProviderError>,
    pub subscription: Result<Subscription, ProviderError>,
    pub runtime_specs: Result<Vec<RuntimeSpecOption>, ProviderError>,
    /// `Err` means that the inventory is incomplete. It never means that it is empty.
    pub runtime_inventory: Result<Vec<RuntimeResource>, ProviderError>,
}

/// How to reach one runtime's Jupyter proxy.
#[derive(Clone)]
pub struct ConnectionInfo {
    pub url: String,
    pub token: SecretProxyToken,
    pub expire_time: String,
    pub expire_wall_s: i64,
    pub endpoint: Option<String>,
    /// Image version of the runtime, from the same reply.
    pub runtime_version: Option<String>,
}

impl fmt::Debug for ConnectionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A proxy URL can carry a query, so only the origin is printed.
        let origin = Url::parse(&self.url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_else(|_| "[invalid]".into());
        f.debug_struct("ConnectionInfo")
            .field("url", &origin)
            .field("token", &self.token)
            .field("expire_time", &self.expire_time)
            .field("runtime_version", &self.runtime_version)
            .finish_non_exhaustive()
    }
}
