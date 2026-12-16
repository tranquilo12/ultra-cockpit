//! Secret strings. They have no `Display` and no `Serialize`, and `Debug` hides the value.
//! Only this crate can read the value back.

use std::fmt;

macro_rules! secret_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub(crate) fn expose(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("[REDACTED]")
            }
        }
    };
}

secret_type!(
    /// A Google OAuth secret: access token, refresh token, client secret or stored credential.
    SecretToken
);
secret_type!(
    /// The token that opens one runtime's Jupyter proxy.
    SecretProxyToken
);
