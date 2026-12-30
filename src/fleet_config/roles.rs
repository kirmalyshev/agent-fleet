//! `[classes]` and `[roles]` of fleet.toml: a model by role (#2823). A role is of a class, a
//! class is a list of profiles, so it says the same for every program. Without `[classes]` the
//! rules alone pick the profile.

use std::collections::BTreeMap;

use clap::ValueEnum;
use serde::Deserialize;

use super::FleetConfig;
use crate::event::Level;

/// How strong a model a piece of work asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Strong,
    Medium,
    Cheap,
}

/// What an agent is started as, where that says more than its level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Coordinator,
    ProjectLead,
    GoalLead,
    Implementer,
    /// Reads a plan or a pull request.
    Reader,
    Analysis,
}

/// How hard the one who spawns an implementer judges its work to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Estimate {
    /// Small, after a pattern that stands.
    Small,
    Ordinary,
    /// Hard, large, or on data and protection.
    Hard,
}

/// Where the class of a role is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetIn {
    BuiltIn,
    Machine,
    Repository,
}

/// One role's model: its class and the profiles that have it (#2823).
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub role: Role,
    pub class: Class,
    pub profiles: Vec<String>,
    pub set_in: SetIn,
}

impl FleetConfig {
    /// Every role's model, an implementer's as without an estimate.
    pub fn models(&self) -> Vec<Model> {
        Role::value_variants()
            .iter()
            .map(|&role| {
                let class = role.class(None, &self.roles);
                Model {
                    role,
                    class,
                    profiles: self.of_class(class),
                    set_in: match () {
                        _ if self.repo_roles.contains(&role) => SetIn::Repository,
                        _ if self.roles.contains_key(&role) => SetIn::Machine,
                        _ => SetIn::BuiltIn,
                    },
                }
            })
            .collect()
    }

    /// The profiles of `[classes]` `class` that there are.
    pub fn of_class(&self, class: Class) -> Vec<String> {
        (self.classes.get(&class).into_iter().flatten())
            .filter(|n| self.profiles.contains_key(*n))
            .cloned()
            .collect()
    }

    /// Whether `profile` may read a plan or a pull request: of a reader's class, or of none.
    pub fn may_read(&self, profile: &str) -> bool {
        let has = |l: &Vec<String>| l.iter().any(|n| n == profile);
        let class = Role::Reader.class(None, &self.roles);
        self.classes.get(&class).is_some_and(has) || !self.classes.values().any(has)
    }

    /// The profile `spawn --reviews` takes with no `--profile`: `reviewer`, unless `[classes]`
    /// says it is none to read with, then the rules and the reader's class choose.
    pub fn default_reviewer(&self) -> Option<&'static str> {
        let fits = self.profiles.contains_key("reviewer") && self.may_read("reviewer");
        (self.classes.is_empty() || fits).then_some("reviewer")
    }

    /// Whether a fallback from `from` to `to` keeps the class: always where `from` is of none.
    pub fn same_class(&self, from: &str, to: &str) -> bool {
        let has = |l: &Vec<String>, p: &str| l.iter().any(|n| n == p);
        !self.classes.values().any(|l| has(l, from))
            || self.classes.values().any(|l| has(l, from) && has(l, to))
    }

    /// The class a successor on `profile` records, where its predecessor's was `old`: that one
    /// while the profile is of it, else the profile's own, or none.
    pub fn successors_class(&self, old: Option<&str>, profile: &str) -> Option<String> {
        let of: Vec<String> = (self.classes.iter())
            .filter(|(_, l)| l.iter().any(|n| n == profile))
            .map(|(c, _)| word(c))
            .collect();
        (of.iter().find(|c| old == Some(c.as_str())))
            .or(of.first())
            .cloned()
    }

    /// What a repository's file, `ours`, may not say over the machine's, `theirs`: `[classes]` is
    /// the machine's alone, and a reader's class is never set lower than the machine has it.
    pub(super) fn keep_machines(&mut self, ours: &str, theirs: Option<&str>) {
        #[derive(Default, Deserialize)]
        struct Said {
            #[serde(default)]
            classes: Classes,
            #[serde(default)]
            roles: Roles,
        }
        let said = |src: &str| toml::from_str::<Said>(src).unwrap_or_default();
        let theirs = theirs.map(said).unwrap_or_default();
        self.repo_roles = said(ours).roles.into_keys().collect();
        self.classes = theirs.classes;
        let floor = theirs.roles.get(&Role::Reader).copied();
        // `Strong` is the least of the order.
        if let Some(c) = self.roles.get(&Role::Reader).copied()
            && c > floor.unwrap_or(Class::Strong)
        {
            self.repo_roles.remove(&Role::Reader);
            match floor {
                Some(f) => self.roles.insert(Role::Reader, f),
                None => self.roles.remove(&Role::Reader),
            };
        }
    }
}

pub type Classes = BTreeMap<Class, Vec<String>>;
pub type Roles = BTreeMap<Role, Class>;

impl Role {
    /// The role of an agent of `level` that was given none; `reviews`: it reads a pull request.
    pub fn of(level: Level, reviews: bool) -> Self {
        match level {
            _ if reviews => Self::Reader,
            Level::RootCoordinator => Self::Coordinator,
            Level::DomainLead | Level::ImplementationLead => Self::GoalLead,
            Level::Implementer => Self::Implementer,
        }
    }

    /// The class of the role: an implementer's estimate first, then what `[roles]` says, then
    /// what is built in.
    pub fn class(self, estimate: Option<Estimate>, set: &Roles) -> Class {
        let estimated = estimate.filter(|_| self == Self::Implementer);
        match estimated {
            Some(Estimate::Small) => Class::Cheap,
            Some(Estimate::Ordinary) => Class::Medium,
            Some(Estimate::Hard) => Class::Strong,
            None => set.get(&self).copied().unwrap_or(match self {
                Self::GoalLead | Self::Implementer => Class::Medium,
                Self::Coordinator | Self::ProjectLead | Self::Reader | Self::Analysis => {
                    Class::Strong
                }
            }),
        }
    }
}

/// `x` as fleet.toml and the command line write it.
pub fn word(x: impl std::fmt::Debug) -> String {
    let mut out = String::new();
    for c in format!("{x:?}").chars() {
        if c.is_uppercase() && !out.is_empty() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The machine's `[classes]`, `[roles]` and `[decide]` reach a repository however its configuration is
    /// put together: with no file of its own (the usual fleet after `init`), with one that only
    /// adds rules, and with a whole one.
    #[test]
    fn the_machines_classes_and_roles_reach_every_repository() {
        let dir = tempfile::tempdir().unwrap();
        let machine = dir.path().join("m");
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n\
             [classes]\nstrong = [\"p\"]\nmedium = [\"p\"]\n[roles]\nreader = \"medium\"\n\
             [review]\nalso = \"a.md\"\nreaders = 2\none_more_for = [\"src/*\"]\n[merge]\nmode = \"ask\"\n\
             [decide]\ndeploy = \"you\"\ncode = \"lead\"\n",
        )
        .unwrap();
        let whole =
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n";
        let own = [
            ("none", None),
            ("adds", Some("ready = \"make\"\n")),
            ("rules", Some("[[rules]]\nprofile = \"p\"\n")),
            ("whole", Some(whole)),
        ];
        for (name, own) in own {
            let checkout = dir.path().join(name);
            std::fs::create_dir_all(checkout.join(".agent-fleet")).unwrap();
            if let Some(src) = own {
                std::fs::write(checkout.join(".agent-fleet/fleet.toml"), src).unwrap();
            }
            let (cfg, _) = crate::fleet_config::load_in(&checkout, Some(&machine)).unwrap();
            assert_eq!(cfg.of_class(Class::Strong), ["p"], "{name}");
            let models = cfg.models();
            let reader = models.iter().find(|m| m.role == Role::Reader).unwrap();
            assert_eq!(
                (reader.class, reader.set_in),
                (Class::Medium, SetIn::Machine),
                "{name}"
            );
            let asks = &cfg.review;
            assert_eq!(
                (asks.also.as_deref(), asks.readers, asks.one_more_for.len()),
                (Some("a.md"), Some(2), 1),
                "{name}"
            );
            let word = |key: &str| cfg.decide.get(key).and_then(toml::Value::as_str);
            assert_eq!(
                (word("deploy"), word("code")),
                (Some("you"), Some("lead")),
                "{name}"
            );
            // A merge reads the machine's word by itself, under the repository's.
            let merge = crate::merge::machine_config(Some(&machine), "o/r").unwrap();
            assert_eq!(merge.mode.as_deref(), Some("ask"), "{name}");
        }
    }

    #[test]
    fn a_repository_neither_names_classes_nor_lowers_the_reader() {
        let file = |extra: &str| {
            format!(
                "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[profiles.q]\nkind = \"codex\"\n[[rules]]\nprofile = [\"p\"]\n{extra}"
            )
        };
        let ours = file(
            "[classes]\ncheap = [\"q\"]\n[roles]\nreader = \"cheap\"\ngoal-lead = \"strong\"\n",
        );
        let theirs = file("[classes]\nstrong = [\"p\", \"gone\"]\nmedium = [\"q\"]\n");
        let mut cfg = FleetConfig::parse(&ours).unwrap();
        cfg.keep_machines(&ours, Some(&theirs));
        assert_eq!(cfg.of_class(Class::Strong), ["p"]);
        assert!(cfg.of_class(Class::Cheap).is_empty());
        let models = cfg.models();
        let of = |r| models.iter().find(|m| m.role == r).unwrap();
        assert_eq!(
            (of(Role::Reader).class, of(Role::Reader).set_in),
            (Class::Strong, SetIn::BuiltIn)
        );
        assert_eq!(
            (of(Role::GoalLead).class, of(Role::GoalLead).set_in),
            (Class::Strong, SetIn::Repository)
        );
        assert_eq!(of(Role::GoalLead).profiles, ["p"]);
        assert!(cfg.same_class("p", "gone") && !cfg.same_class("p", "q"));
        assert!(cfg.same_class("elsewhere", "q"));
        cfg.keep_machines(&ours, None);
        assert!(cfg.classes.is_empty() && cfg.same_class("p", "q"));
    }

    #[test]
    fn the_default_reviewer_holds_where_it_may_read() {
        let base = "brief = \"b.md\"\n[profiles.reviewer]\nkind = \"claude\"\n[profiles.big]\nkind = \"claude\"\n[[rules]]\nprofile = \"big\"\n";
        let with = |classes: &str| FleetConfig::parse(&format!("{base}{classes}")).unwrap();
        assert_eq!(with("").default_reviewer(), Some("reviewer"));
        let other = with("[classes]\nstrong = [\"big\"]\n");
        assert_eq!(other.default_reviewer(), Some("reviewer"), "of no class");
        let strong = with("[classes]\nstrong = [\"reviewer\"]\n");
        assert_eq!(strong.default_reviewer(), Some("reviewer"));
        let cheap = with("[classes]\nstrong = [\"big\"]\ncheap = [\"reviewer\"]\n");
        assert_eq!(cheap.default_reviewer(), None);
    }

    #[test]
    fn a_successor_records_the_class_of_the_profile_it_takes() {
        let cfg = FleetConfig::parse(
            "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\n[profiles.mid]\nkind = \"claude\"\n[profiles.odd]\nkind = \"claude\"\n[[rules]]\nprofile = \"big\"\n\
             [classes]\nstrong = [\"big\"]\nmedium = [\"mid\", \"big\"]\n",
        )
        .unwrap();
        let after = |old, to| cfg.successors_class(old, to);
        assert_eq!(after(Some("medium"), "big").as_deref(), Some("medium"));
        assert_eq!(after(Some("strong"), "mid").as_deref(), Some("medium"));
        assert_eq!(after(Some("strong"), "odd"), None);
        assert_eq!(after(None, "mid").as_deref(), Some("medium"));
    }

    /// The table the operator approved.
    #[test]
    fn a_role_has_its_class_and_an_implementers_estimate_decides() {
        let none = Roles::new();
        for (role, class) in [
            (Role::Coordinator, Class::Strong),
            (Role::ProjectLead, Class::Strong),
            (Role::GoalLead, Class::Medium),
            (Role::Implementer, Class::Medium),
            (Role::Reader, Class::Strong),
            (Role::Analysis, Class::Strong),
        ] {
            assert_eq!(role.class(None, &none), class, "{role:?}");
        }
        let set = Roles::from([(Role::Implementer, Class::Strong)]);
        assert_eq!(Role::Implementer.class(None, &set), Class::Strong);
        assert_eq!(
            Role::Implementer.class(Some(Estimate::Small), &set),
            Class::Cheap
        );
        assert_eq!(
            Role::Analysis.class(Some(Estimate::Small), &none),
            Class::Strong
        );
        assert_eq!(Role::of(Level::DomainLead, false), Role::GoalLead);
        assert_eq!(Role::of(Level::Implementer, true), Role::Reader);
        assert_eq!(word(Role::ProjectLead), "project-lead");
    }
}
