//! Persistent application routing rules: validated match data that maps an
//! application (by process binary or application name) to a bus.
//!
//! Rules are pure data — they are never executed, never contain paths or
//! shell fragments, and are matched by exact string equality. See
//! `docs/routing.md` for the precedence policy.

use serde::{Deserialize, Serialize};

/// Maximum number of persisted rules. Bounded so IPC responses and the rules
/// file stay small.
pub const MAX_RULES: usize = 64;

/// Maximum matcher length. Application names and process binaries are short;
/// anything longer is almost certainly garbage.
pub const MAX_MATCH_LEN: usize = 128;

/// Highest routable bus id. Applications can be routed to any of the six
/// buses; the Stream output is not a bus target.
pub const MAX_APP_BUS: u32 = 5;

/// One persisted rule: "this application goes to this bus".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingRule {
    /// Exact `application.name` match.
    pub app_name: Option<String>,
    /// Exact `application.process.binary` match (basename, no path).
    pub process_binary: Option<String>,
    /// Target bus id (0..=MAX_APP_BUS).
    pub bus: u32,
}

/// Why a rule was rejected. Client-safe; rendered into IPC error reports.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RuleError {
    #[error("a rule needs at least one matcher (app_name or process_binary)")]
        EmptyMatcher,

    #[error("matcher is empty")]
        BlankMatcher,

    #[error("matcher exceeds {MAX_MATCH_LEN} characters")]
        MatcherTooLong,

    #[error("matcher contains forbidden characters")]
        IllegalMatcher,

    #[error("bus id {0} is not routable (supported 0..={MAX_APP_BUS})")]
        InvalidBus(u32),

    #[error("rule limit {MAX_RULES} reached")]
        TooManyRules,

    #[error("no rule exists at index {0}")]
        NotFound(usize),

    #[error("identical rule already exists at index {0}")]
        Duplicate(usize),
}

impl RoutingRule {
    /// Validates everything serde cannot express. A rule that fails here is
    /// never applied and never persisted.
    pub fn validate(&self) -> Result<(), RuleError> {
        let mut matchers = 0;
        for m in [&self.app_name, &self.process_binary] {
            let Some(m) = m else { continue };
            matchers += 1;
            validate_matcher(m)?;
        }
        if matchers == 0 {
            return Err(RuleError::EmptyMatcher);
        }
        if self.bus > MAX_APP_BUS {
            return Err(RuleError::InvalidBus(self.bus));
        }
        Ok(())
    }

    /// Exact-match specificity: a process-binary match is more specific than
    /// an application-name match. Manual moves outrank both (caller side).
    fn matches(&self, app_name: Option<&str>, process_binary: Option<&str>) -> bool {
        (self.process_binary.is_some() && self.process_binary.as_deref() == process_binary)
            || (self.app_name.is_some() && self.app_name.as_deref() == app_name)
    }

    /// Specificity rank used by precedence: higher wins.
    fn specificity(&self) -> u8 {
        // A rule may match on both fields; rank by the strongest matcher.
        let mut rank = 0;
        if self.app_name.is_some() {
            rank = rank.max(1);
        }
        if self.process_binary.is_some() {
            rank = rank.max(2);
        }
        rank
    }
}

fn validate_matcher(m: &str) -> Result<(), RuleError> {
    if m.is_empty() {
        return Err(RuleError::BlankMatcher);
    }
    if m.len() > MAX_MATCH_LEN {
        return Err(RuleError::MatcherTooLong);
    }
    // Matchers are names, never paths or control input: no separators, no
    // control characters, no whitespace games.
    let bad = m
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | ';' | '$' | '`' | '|' | '&'));
    if bad {
        return Err(RuleError::IllegalMatcher);
    }
    Ok(())
}

/// Ordered rule set with the precedence decision in one place.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleSet {
    rules: Vec<RoutingRule>,
}

impl RuleSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_rules(rules: Vec<RoutingRule>) -> Result<Self, RuleError> {
        let mut set = Self::new();
        for rule in rules {
            set.add(rule)?;
        }
        Ok(set)
    }

    /// Validates and appends a rule. Returns its index. Exact duplicates are
    /// rejected so callers cannot create ambiguous shadows by accident.
    pub fn add(&mut self, rule: RoutingRule) -> Result<usize, RuleError> {
        rule.validate()?;
        if self.rules.len() >= MAX_RULES {
            return Err(RuleError::TooManyRules);
        }
        if let Some(index) = self.rules.iter().position(|r| *r == rule) {
            return Err(RuleError::Duplicate(index));
        }
        self.rules.push(rule);
        Ok(self.rules.len() - 1)
    }

    /// Removes the rule at `index`. Out-of-range indices are an error.
    pub fn remove(&mut self, index: usize) -> Result<RoutingRule, RuleError> {
        if index >= self.rules.len() {
            return Err(RuleError::NotFound(index));
        }
        Ok(self.rules.remove(index))
    }

    pub fn rules(&self) -> &[RoutingRule] {
        &self.rules
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Applies the precedence policy: strongest matcher wins; the earliest
    /// rule breaks ties. Returns the bus id, or `None` when nothing matches
    /// (the caller then falls back to the System bus).
    pub fn decide(&self, app_name: Option<&str>, process_binary: Option<&str>) -> Option<u32> {
        let mut best: Option<(&RoutingRule, u8, usize)> = None;
        for (index, rule) in self.rules.iter().enumerate() {
            if !rule.matches(app_name, process_binary) {
                continue;
            }
            let specificity = rule.specificity();
            let better = match best {
                None => true,
                Some((_, best_spec, best_index)) => {
                    specificity > best_spec || (specificity == best_spec && index < best_index)
                }
            };
            if better {
                best = Some((rule, specificity, index));
            }
        }
        best.map(|(rule, _, _)| rule.bus)
    }

    /// Round-trips through TOML for the persisted rules file.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// Parses the persisted file, validating every entry. A malformed file
    /// yields an error and no partial state.
    pub fn from_toml(text: &str) -> Result<Self, RuleSetParseError> {
        let raw: RuleSet = toml::from_str(text).map_err(RuleSetParseError::Syntax)?;
        RuleSet::from_rules(raw.rules).map_err(RuleSetParseError::InvalidRule)
    }
}

/// Why the persisted rules file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum RuleSetParseError {
    #[error("rules file is not valid TOML: {0}")]
    Syntax(toml::de::Error),

    #[error("rules file contains an invalid rule: {0}")]
    InvalidRule(RuleError),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(app: Option<&str>, bin: Option<&str>, bus: u32) -> RoutingRule {
        RoutingRule {
            app_name: app.map(str::to_string),
            process_binary: bin.map(str::to_string),
            bus,
        }
    }

    #[test]
    fn rejects_garbage_but_accepts_realistic_names() {
        assert!(rule(Some("Discord"), None, 1).validate().is_ok());
        assert!(rule(None, Some("chrome"), 0).validate().is_ok());
        assert!(rule(Some("x"), None, 5).validate().is_ok());
        // Bus 6 is the Mic-internal... still routable; 6 is > MAX? MAX=5.
        assert!(rule(Some("x"), None, 6).validate().is_err());
        assert!(rule(Some("x"), None, 99).validate().is_err());
        assert!(rule(None, None, 0).validate().is_err());
        assert!(rule(Some(""), None, 0).validate().is_err());
        assert!(rule(Some("a".repeat(MAX_MATCH_LEN + 1).as_str()), None, 0).validate().is_err());
        assert!(rule(Some("rm -rf /"), None, 0).validate().is_err());
        assert!(rule(Some("a/b"), None, 0).validate().is_err());
        assert!(rule(Some("a;b"), None, 0).validate().is_err());
        assert!(rule(Some("weird\nname"), None, 0).validate().is_err());
    }

    #[test]
    fn duplicate_rules_are_rejected() {
        let mut set = RuleSet::new();
        set.add(rule(Some("A"), None, 1)).unwrap();
        assert!(matches!(set.add(rule(Some("A"), None, 1)), Err(RuleError::Duplicate(0))));
        // Same matcher, different bus is allowed (precedence picks one).
        set.add(rule(Some("A"), None, 2)).unwrap();
        // Bus limit enforced.
        let mut full = RuleSet::new();
        for i in 0..MAX_RULES {
            full.add(rule(Some(&format!("app{i}")), None, 0)).unwrap();
        }
        assert!(matches!(
            full.add(rule(Some("one-more"), None, 0)),
            Err(RuleError::TooManyRules)
        ));
    }

    #[test]
    fn binary_match_beats_name_match_and_first_wins_ties() {
        let mut set = RuleSet::new();
        set.add(rule(Some("Browser"), None, 5)).unwrap(); // name match, early
        set.add(rule(Some("Browser"), Some("chrome"), 0)).unwrap(); // binary, stronger
        set.add(rule(Some("Browser"), None, 3)).unwrap(); // same specificity as first
        assert_eq!(set.decide(Some("Browser"), Some("chrome")), Some(0));
        assert_eq!(set.decide(Some("Browser"), None), Some(5));
        assert_eq!(set.decide(Some("Other"), None), None);
    }

    #[test]
    fn binary_match_wins_even_when_later() {
        let mut set = RuleSet::new();
        set.add(rule(Some("Spotify"), None, 2)).unwrap();
        set.add(rule(None, Some("spotify"), 3)).unwrap();
        assert_eq!(set.decide(Some("Spotify"), Some("spotify")), Some(3));
    }

    #[test]
    fn toml_round_trip_preserves_order_and_validates() {
        let mut set = RuleSet::new();
        set.add(rule(Some("Discord"), None, 1)).unwrap();
        set.add(rule(None, Some("obs"), 2)).unwrap();
        let text = set.to_toml().unwrap();
        let back = RuleSet::from_toml(&text).unwrap();
        assert_eq!(back, set);
        // Partial garbage fails the whole load.
        let bad = "[[rules]]\napp_name = 'ok'\nbus = 99\n";
        assert!(matches!(
            RuleSet::from_toml(bad),
            Err(RuleSetParseError::InvalidRule(_))
        ));
        let nonsense = "this is not toml [[[";
        assert!(matches!(
            RuleSet::from_toml(nonsense),
            Err(RuleSetParseError::Syntax(_))
        ));
    }
}
