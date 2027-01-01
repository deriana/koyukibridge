//! Lightweight declarative automation rules (`bridge-rules.json`).

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleTrigger {
    LanConnected,
    OtpReceived,
    DropReceived,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RuleAction {
    Notify { title: String, body: String },
    Log { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutomationRule {
    pub name: String,
    pub trigger: RuleTrigger,
    pub enabled: bool,
    #[serde(flatten)]
    pub action: RuleAction,
}

pub fn default_rules_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-rules.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-rules.json"))
}

pub fn load_rules_from(path: &Path) -> Vec<AutomationRule> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<AutomationRule>>(&b).ok())
        .unwrap_or_default()
}

/// Turn one rule on or off. The name must match too, so a file edited meanwhile never toggles another rule.
pub fn set_rule_enabled_at(path: &Path, index: usize, name: &str, enabled: bool) -> Result<()> {
    let mut rules = load_rules_from(path);
    let rule = rules
        .get_mut(index)
        .filter(|r| r.name == name)
        .ok_or_else(|| anyhow!("rule '{name}' not found, reload the rules"))?;
    rule.enabled = enabled;
    std::fs::write(path, serde_json::to_vec_pretty(&rules)?)?;
    Ok(())
}

pub fn matching_rules(rules: &[AutomationRule], trigger: RuleTrigger) -> Vec<&AutomationRule> {
    rules
        .iter()
        .filter(|r| r.enabled && r.trigger == trigger)
        .collect()
}

pub fn fire_rules(trigger: RuleTrigger) {
    let rules = load_rules_from(&default_rules_path());
    for rule in matching_rules(&rules, trigger) {
        match &rule.action {
            RuleAction::Notify { title, body } => crate::app::notify_local(title, body),
            RuleAction::Log { message } => tracing::info!(rule = %rule.name, "{message}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_rules_filters_enabled_and_trigger() {
        let rules = vec![
            AutomationRule {
                name: "on-lan".into(),
                trigger: RuleTrigger::LanConnected,
                enabled: true,
                action: RuleAction::Log {
                    message: "lan up".into(),
                },
            },
            AutomationRule {
                name: "disabled".into(),
                trigger: RuleTrigger::LanConnected,
                enabled: false,
                action: RuleAction::Log {
                    message: "nope".into(),
                },
            },
        ];
        let matched = matching_rules(&rules, RuleTrigger::LanConnected);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "on-lan");
        assert!(matching_rules(&rules, RuleTrigger::DropReceived).is_empty());
    }

    #[test]
    fn set_rule_enabled_persists_and_checks_name() {
        let path = std::env::temp_dir().join(format!("koyukibridge-rules-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"[{"name":"otp","trigger":"otp_received","enabled":true,"action":"notify","title":"OTP","body":"new code"}]"#,
        )
        .unwrap();
        assert!(set_rule_enabled_at(&path, 0, "other", false).is_err());
        assert!(set_rule_enabled_at(&path, 1, "otp", false).is_err());
        set_rule_enabled_at(&path, 0, "otp", false).unwrap();
        let rules = load_rules_from(&path);
        assert!(!rules[0].enabled);
        assert_eq!(
            rules[0].action,
            RuleAction::Notify { title: "OTP".into(), body: "new code".into() }
        );
        let _ = std::fs::remove_file(&path);
    }
}
