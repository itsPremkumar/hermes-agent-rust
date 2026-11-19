//! Pure provider-registry semantics ported from `providers/__init__.py`.
//!
//! Discovery (plugin import, entry points, filesystem precedence) is owned by
//! F8. This module owns the deterministic lookup/alias/host-match layer that
//! every transport and auth call depends on.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    pub name: String,
    pub aliases: Vec<String>,
    pub hostnames: Vec<String>,
    pub metadata_hostnames: Vec<String>,
}

impl ProviderProfile {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            aliases: Vec::new(),
            hostnames: Vec::new(),
            metadata_hostnames: Vec::new(),
        }
    }
}

/// Registration layers: process-wide profiles and one per-profile-home layer.
/// Last registration of a canonical name wins, matching Python's
/// `register_provider` (user plugins shadow bundled profiles).
#[derive(Debug, Default)]
pub struct Registry {
    shared: Vec<ProviderProfile>,
    shared_aliases: HashMap<String, String>,
    sources: HashMap<String, String>,
    layer: Vec<ProviderProfile>,
    layer_aliases: HashMap<String, String>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a profile into the process-wide ("bundled") or home layer.
    pub fn register(&mut self, profile: ProviderProfile, source: &str, home_layer: bool) {
        if home_layer {
            if let Some(pos) = self.layer.iter().position(|p| p.name == profile.name) {
                self.layer.remove(pos);
            }
            self.layer_aliases
                .retain(|_, canonical| canonical != &profile.name);
            for alias in &profile.aliases {
                self.layer_aliases
                    .insert(alias.clone(), profile.name.clone());
            }
            self.layer.push(profile);
            return;
        }

        if let Some(pos) = self.shared.iter().position(|p| p.name == profile.name) {
            self.shared.remove(pos);
        }
        for alias in &profile.aliases {
            self.shared_aliases.remove(alias);
        }
        for alias in &profile.aliases {
            self.shared_aliases
                .insert(alias.clone(), profile.name.clone());
        }
        self.sources
            .insert(profile.name.clone(), source.to_string());
        self.shared.push(profile);
    }

    fn canonical(&self, name: &str) -> String {
        self.layer_aliases
            .get(name)
            .or_else(|| self.shared_aliases.get(name))
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    fn profile(&self, canonical: &str) -> Option<&ProviderProfile> {
        self.layer
            .iter()
            .find(|p| p.name == canonical)
            .or_else(|| self.shared.iter().find(|p| p.name == canonical))
    }

    /// Python `get_provider_profile` name resolution. `named_custom` is the
    /// config lookup result injected by the caller (keeps this function pure).
    pub fn lookup(&self, name: &str, named_custom: bool) -> Option<&str> {
        let canonical = self.canonical(name);
        if let Some(profile) = self.profile(&canonical) {
            return Some(profile.name.as_str());
        }
        if name.to_lowercase().starts_with("custom:") {
            return self.lookup("custom", false).map(|_| "custom");
        }
        if named_custom {
            return self.lookup("custom", false).map(|_| "custom");
        }
        None
    }

    /// Python `provider_source`: home-layer plugins report "user".
    pub fn provider_source(&self, name: &str) -> Option<&str> {
        let canonical = self.canonical(name);
        if self.layer.iter().any(|p| p.name == canonical) {
            return Some("user");
        }
        self.sources.get(&canonical).map(String::as_str)
    }

    /// Python `list_providers`: shared profiles minus home-shadowed names,
    /// then the home layer's profiles in registration order.
    pub fn list_providers(&self) -> Vec<&str> {
        let mut result: Vec<&str> = self
            .shared
            .iter()
            .filter(|p| !self.layer.iter().any(|l| l.name == p.name))
            .map(|p| p.name.as_str())
            .collect();
        result.extend(self.layer.iter().map(|p| p.name.as_str()));
        result
    }

    /// Python `base_url_hostname`: lowercased hostname, tolerant of a bare
    /// `host[:port][/path]`, trailing dot stripped.
    pub fn base_url_hostname(base_url: &str) -> String {
        let raw = base_url.trim();
        if raw.is_empty() {
            return String::new();
        }
        let authority = if let Some(index) = raw.find("://") {
            &raw[index + 3..]
        } else {
            raw.strip_prefix("//").unwrap_or(raw)
        };
        let host_port = authority.split(['/', '?', '#']).next().unwrap_or(authority);
        let host = match host_port.rsplit_once('@') {
            Some((_, rest)) => rest,
            None => host_port,
        };
        let host = match host.rsplit_once(':') {
            Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
            _ => host,
        };
        host.trim_end_matches('.').to_lowercase()
    }

    /// Python `_host_claims`: exact or strict subdomain, no substring match.
    pub fn host_claims(host: &str, claimed: &str) -> bool {
        let claimed = claimed.trim().to_lowercase();
        let claimed = claimed.trim_end_matches('.');
        if claimed.is_empty() {
            return false;
        }
        host == claimed || host.ends_with(&format!(".{claimed}"))
    }

    /// Python `profile_for_host`: first registered profile whose declared
    /// hostnames claim the URL host. `metadata` also matches metadata hosts.
    pub fn profile_for_host(&self, url: &str, metadata: bool) -> Option<&str> {
        let host = Self::base_url_hostname(url);
        if host.is_empty() {
            return None;
        }
        for name in self.list_providers() {
            let Some(profile) = self.profile(name) else {
                continue;
            };
            let mut hosts: Vec<&String> = profile.hostnames.iter().collect();
            if metadata {
                hosts.extend(profile.metadata_hostnames.iter());
            }
            if hosts
                .iter()
                .any(|claimed| Self::host_claims(&host, claimed))
            {
                return Some(name);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_and_home_override() {
        let mut r = Registry::new();
        let mut bundled = ProviderProfile::new("openai");
        bundled.aliases.push("oai".to_string());
        r.register(bundled, "bundled", false);
        assert_eq!(r.lookup("oai", false), Some("openai"));
        assert_eq!(r.provider_source("oai"), Some("bundled"));

        r.register(ProviderProfile::new("openai"), "user", true);
        assert_eq!(r.provider_source("openai"), Some("user"));
        assert_eq!(r.list_providers(), vec!["openai"]);
    }

    #[test]
    fn host_claim_needs_dot_boundary() {
        assert!(Registry::host_claims(
            "sub.api.openai.com",
            "api.openai.com"
        ));
        assert!(!Registry::host_claims(
            "evilapi.openai.com",
            "api.openai.com"
        ));
    }
}
