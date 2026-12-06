//! Strip secrets from exported objects.

use serde_json::Value;
use zeroize::Zeroizing;

/// Replacement written in place of a secret.
pub const REDACTED: &str = "<redacted>";

/// Whether a JSON key names a secret. Matches the key names the Network API uses for
/// WiFi passphrases, pre-shared keys and RADIUS shared secrets, plus the generic spellings.
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("passphrase")
        || k.contains("password")
        || k.contains("secret")
        || k.contains("presharedkey")
        || k == "psk"
}

/// Replace every string under a secret key with [`REDACTED`], zeroizing the memory it occupied.
/// Returns how many were replaced.
pub fn redact(value: &mut Value) -> usize {
    match value {
        Value::Object(map) => {
            let mut n = 0;
            for (key, v) in map.iter_mut() {
                if is_secret_key(key) && v.is_string() {
                    if let Value::String(s) = std::mem::replace(v, Value::String(REDACTED.into())) {
                        drop(Zeroizing::new(s));
                    }
                    n += 1;
                } else {
                    n += redact(v);
                }
            }
            n
        }
        Value::Array(items) => items.iter_mut().map(redact).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn redacts_nested_and_listed_secrets() {
        let mut v = json!({
            "name": "guest",
            "securityConfiguration": {
                "passphrase": "hunter2",
                "presharedKeys": [{"password": "a", "networkId": "x"}],
                "radiusConfiguration": {"authenticationServers": [{"secret": "s"}]}
            }
        });
        assert_eq!(redact(&mut v), 3);
        assert_eq!(v["name"], "guest");
        assert_eq!(v["securityConfiguration"]["passphrase"], REDACTED);
        assert_eq!(
            v["securityConfiguration"]["presharedKeys"][0]["password"],
            REDACTED
        );
        assert_eq!(
            v["securityConfiguration"]["presharedKeys"][0]["networkId"],
            "x"
        );
        assert_eq!(
            v["securityConfiguration"]["radiusConfiguration"]["authenticationServers"][0]["secret"],
            REDACTED
        );
    }

    #[test]
    fn leaves_non_string_values_under_secret_keys() {
        let mut v = json!({"passwordRequired": true});
        assert_eq!(redact(&mut v), 0);
        assert_eq!(v["passwordRequired"], true);
    }
}
