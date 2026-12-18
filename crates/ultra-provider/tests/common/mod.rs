//! Shared setup: one simulator, an in-memory Keychain and one session manager.
//!
//! Nothing here reaches a real host or a real Keychain item.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ultra_domain::{Accelerator, HardwareSpecKey};
use ultra_provider::simulator::{self, Simulator};
use ultra_provider::{
    AuthSource, CreateRequest, DEFAULT_PINNED_RUNTIME_VERSION, EndpointConfig, MockKeychainReader,
    ProfileAuth, SessionManager, VerifiedSession,
};
use uuid::Uuid;

pub const SERVICE: &str = "google-colab-cli";
pub const ACCOUNT: &str = "oauth_token";

pub struct Harness {
    pub sim: Simulator,
    pub config: EndpointConfig,
    pub keychain: Arc<MockKeychainReader>,
    pub sessions: SessionManager,
}

impl Harness {
    pub async fn start() -> Self {
        Self::build(None).await
    }

    /// A short request limit, so that a timeout test does not take 8 s.
    pub async fn with_request_timeout(timeout: Duration) -> Self {
        Self::build(Some(timeout)).await
    }

    async fn build(request_timeout: Option<Duration>) -> Self {
        let sim = Simulator::start().await.unwrap();
        let mut config = sim.config();
        if let Some(timeout) = request_timeout {
            config.request_timeout = timeout;
        }
        let keychain = Arc::new(MockKeychainReader::default());
        keychain.insert(SERVICE, ACCOUNT, simulator::oauth_credential_json());
        let sessions = SessionManager::new(config.clone(), keychain.clone()).unwrap();
        Self {
            sim,
            config,
            keychain,
            sessions,
        }
    }

    pub fn profile(&self) -> ProfileAuth {
        ProfileAuth {
            profile_id: "primary".into(),
            source: AuthSource::OauthKeychain {
                service: SERVICE.into(),
                account: ACCOUNT.into(),
            },
            quota_project: Some(simulator::QUOTA_PROJECT.into()),
            expected_subject_id: None,
        }
    }

    pub async fn session(&self) -> Arc<VerifiedSession> {
        self.sessions.session(&self.profile()).await.unwrap()
    }
}

pub fn l4() -> HardwareSpecKey {
    HardwareSpecKey::from_accelerator(Accelerator::L4Ada)
}

pub fn runtime_id() -> String {
    format!("uc-{}", Uuid::new_v4().simple())
}

pub fn create_request() -> CreateRequest {
    CreateRequest {
        request_id: Uuid::new_v4(),
        runtime_id: runtime_id(),
        spec: l4(),
        version: DEFAULT_PINNED_RUNTIME_VERSION.into(),
    }
}

/// A directory below the Cargo target directory. It is removed on drop.
pub struct ScratchDir(PathBuf);

impl ScratchDir {
    pub fn new(label: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{label}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
