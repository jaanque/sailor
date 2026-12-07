// Loads registry configuration and auth tokens from `.npmrc` files and environment variables.
// Supports default registry, scoped registries (`@scope:registry`), and `${ENV_VAR}` token expansion.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;
use url::Url;

pub const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org";

#[derive(Debug, Clone)]
pub struct RegistryConfig {
    pub registry: String,
    pub scoped_registries: HashMap<String, String>,
    pub auth_tokens: HashMap<String, String>,
    pub env_npm_token: Option<String>,
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            registry: DEFAULT_REGISTRY.to_string(),
            scoped_registries: HashMap::new(),
            auth_tokens: HashMap::new(),
            env_npm_token: None,
        }
    }
}

fn expand_env_vars(val: &str) -> String {
    let mut out = String::with_capacity(val.len());
    let mut rest = val;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var_name = &after[..end];
            if let Ok(v) = env::var(var_name) {
                out.push_str(&v);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

impl RegistryConfig {
    pub fn load(cwd: &Path, cli_registry: Option<&str>) -> Self {
        let mut cfg = Self::default();

        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            let user_npmrc = Path::new(&home).join(".npmrc");
            cfg.apply_npmrc_file(&user_npmrc);
        }
        cfg.apply_npmrc_file(&cwd.join(".npmrc"));

        if let Ok(env_reg) = env::var("npm_config_registry") {
            let trimmed = env_reg.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                cfg.registry = trimmed.to_string();
            }
        }
        if let Ok(tok) = env::var("NPM_TOKEN")
            && !tok.trim().is_empty()
        {
            cfg.env_npm_token = Some(tok.trim().to_string());
        }
        if let Some(reg) = cli_registry {
            let trimmed = reg.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                cfg.registry = trimmed.to_string();
            }
        }
        cfg
    }

    fn apply_npmrc_file(&mut self, path: &Path) {
        let Ok(content) = fs::read_to_string(path) else {
            return;
        };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = expand_env_vars(val.trim().trim_matches('"').trim_matches('\''));

            if key == "registry" {
                let r = val.trim_end_matches('/');
                if !r.is_empty() {
                    self.registry = r.to_string();
                }
            } else if key.starts_with('@') && key.ends_with(":registry") {
                let scope = key.trim_end_matches(":registry").to_string();
                let r = val.trim_end_matches('/');
                if !r.is_empty() {
                    self.scoped_registries.insert(scope, r.to_string());
                }
            } else if key.starts_with("//") && key.ends_with(":_authToken") {
                let prefix = key
                    .trim_end_matches(":_authToken")
                    .trim_start_matches("//")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                if !val.is_empty() {
                    self.auth_tokens.insert(prefix, val);
                }
            }
        }
    }

    pub fn registry_for_pkg(&self, pkg_name: &str) -> &str {
        if let Some(scope) = pkg_name.strip_prefix('@').and_then(|r| r.split_once('/')).map(|(s, _)| s) {
            let full_scope = format!("@{scope}");
            if let Some(reg) = self.scoped_registries.get(&full_scope) {
                return reg.as_str();
            }
        }
        self.registry.as_str()
    }

    pub fn auth_token_for_url(&self, raw_url: &str) -> Option<&str> {
        let parsed = Url::parse(raw_url).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let host_port = match parsed.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        if let Some(tok) = self.auth_tokens.get(&host_port).or_else(|| self.auth_tokens.get(&host)) {
            return Some(tok.as_str());
        }
        // Only send generic NPM_TOKEN to the configured registry host
        if let Ok(reg_url) = Url::parse(&self.registry)
            && reg_url.host_str().map(str::to_ascii_lowercase).as_deref() == Some(host.as_str())
        {
            return self.env_npm_token.as_deref();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_npmrc_parsing_and_scopes() {
        let base = env::temp_dir().join(format!("sailor-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(
            base.join(".npmrc"),
            "registry=https://npm.example.com/\n@myorg:registry=https://pkg.myorg.dev/\n//npm.example.com/:_authToken=tok123\n",
        )
        .unwrap();

        let cfg = RegistryConfig::load(&base, None);
        assert_eq!(cfg.registry_for_pkg("lodash"), "https://npm.example.com");
        assert_eq!(cfg.registry_for_pkg("@myorg/ui"), "https://pkg.myorg.dev");
        assert_eq!(
            cfg.auth_token_for_url("https://npm.example.com/lodash"),
            Some("tok123")
        );
        assert_eq!(cfg.auth_token_for_url("https://evil.com/lodash"), None);

        let _ = fs::remove_dir_all(&base);
    }
}
