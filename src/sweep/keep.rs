//! Why a sweep keeps something, as a value: who hears of it (`Class`), the reason its dedupe key
//! and its `sweep.kept` code name, and the text. Whoever finds the reason says its class, so a
//! new reason cannot land in one by its wording. Only what a repository's own `retire` script
//! prints arrives as text (`Keep::hook_said`).

use super::Phrase;

/// In a refusal's text, what comes after this is evidence: a commit's subject, GitHub's answer,
/// the command to run. It changes from pass to pass and names neither class nor episode.
const EVIDENCE: &str = ". Seen now: ";

/// What `select_told` does with a keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Expected state rather than news: a live agent holds it, time alone will take it, or a
    /// person keeps it. Nobody can act on it, so it is never told.
    Quiet,
    /// An unreadable path inside: the one keep a person can act on, so it becomes an ask.
    Unreadable,
    /// The sweep itself is broken (its configuration, a repo's clean, a cache prune, a
    /// filesystem that cannot be read). It has no size, so the floor must not silence it.
    Problem,
    /// Work that may exist nowhere else: uncommitted or unpushed changes, a stopped rebase or
    /// bisect, commits no branch or merged PR protects. News however small the tree is.
    Work,
    /// Bytes that stay: told only over `KEPT_TELL_FLOOR`.
    Plain,
}

/// One reason something was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keep {
    class: Class,
    text: String,
    /// The part that names the episode when the text also carries evidence: the pid that happened
    /// to hold it, a command's stderr. `None`: the text itself.
    stable: Option<Box<str>>,
    /// What a refusal says before its evidence (`EVIDENCE`): `stable` wherever it was met.
    fixed: Option<Box<str>>,
    /// `stable` once a removal failed on it.
    failed: Option<Box<str>>,
    /// It lies loose in a temp folder and nothing says whose it is: many small ones are one line.
    loose: bool,
    /// For `Unreadable`: the proof itself, without what is written around it. One path is one ask
    /// however the sweep reached it.
    unreadable: Option<Box<str>>,
    /// Its evidence names a person's file: `sent` leaves it out.
    private: bool,
}

impl Keep {
    pub fn new(class: Class, text: impl Into<String>) -> Self {
        Keep {
            class,
            text: text.into(),
            stable: None,
            fixed: None,
            failed: None,
            loose: false,
            unreadable: None,
            private: false,
        }
    }

    /// The same reason, of an entry lying loose in a temp folder.
    pub(crate) fn loose(self) -> Self {
        Keep {
            loose: true,
            ..self
        }
    }

    pub(super) fn is_loose(&self) -> bool {
        self.loose
    }

    pub fn quiet(text: impl Into<String>) -> Self {
        Self::new(Class::Quiet, text)
    }

    pub fn problem(text: impl Into<String>) -> Self {
        Self::new(Class::Problem, text)
    }

    pub fn work(text: impl Into<String>) -> Self {
        Self::new(Class::Work, text)
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(Class::Plain, text)
    }

    /// A command failed, as `<what and how>: <its output>`. The output is evidence.
    pub fn output(text: String) -> Self {
        let head = text.split_once(": ").map(|(head, _)| head.into());
        Keep {
            stable: head,
            ..Self::problem(text)
        }
    }

    /// A path that cannot be read, as `<path> (owner uid <n>): <error>`.
    pub fn unreadable(what: &str) -> Self {
        let text = format!("{}{what}", Phrase::Unreadable);
        Keep {
            unreadable: Some(text.as_str().into()),
            ..Self::new(Class::Unreadable, text)
        }
    }

    /// Something could not be read or proven, so it stays.
    pub fn unproven(why: impl std::fmt::Display) -> Self {
        Self::plain(format!("unproven: {why}"))
    }

    pub fn in_use_by(pid: u32, name: &str) -> Self {
        Self::plain(format!("in use by pid {pid}{name}")).stable("in use by pid")
    }

    pub fn leaked(pids: &[u32]) -> Self {
        let text = format!("in use; leaked pids {pids:?} not stopped (host log says why)");
        Self::plain(text).stable("in use; leaked pids not stopped")
    }

    pub fn no_idle_shell(pid: u32, what: &str) -> Self {
        let held = |pid: &str| format!("pid {pid} ({what}) in it is no idle shell");
        Self::plain(held(&pid.to_string())).stable(held("<pid>"))
    }

    pub fn pr_lookup_failed(error: &str) -> Self {
        let stable = format!("{}; PR lookup failed", Phrase::Unpushed);
        Self::work(format!("{stable}: {error}")).stable(stable)
    }

    pub fn prs_unreadable(error: &str) -> Self {
        let stable = Phrase::PrsUnreadable.text();
        Self::work(format!("{stable}: {error}")).stable(stable)
    }

    /// `git <args>` failed; its stderr is evidence once a removal failed on it.
    pub fn git(args: &[&str], error: String) -> Self {
        let head = format!("git {}", args.join(" "));
        Keep {
            failed: error.starts_with(&head).then(|| head.into()),
            ..Self::plain(error)
        }
    }

    /// What a repository's own `retire` script printed: text is all it gives, so its class is
    /// read from the phrases it shares with the sweep. Class and key come from what stands
    /// before `EVIDENCE`; people see all of it.
    pub fn hook_said(why: impl Into<String>) -> Self {
        let text = why.into();
        if let Some((fixed, _)) = text.split_once(EVIDENCE) {
            let keep = Self::hook_said(fixed);
            return Keep {
                fixed: Some(fixed.into()),
                text,
                ..keep
            };
        }
        if let Some(at) = text.find(Phrase::Unreadable.text()) {
            return Keep {
                unreadable: Some(text[at..].into()),
                ..Self::new(Class::Unreadable, text)
            };
        }
        let work = [
            Phrase::Uncommitted,
            Phrase::Unpushed,
            Phrase::Reflog,
            Phrase::CannotPatch,
            Phrase::NoBranch,
            Phrase::NoRemote,
        ];
        if work.iter().any(|p| text.contains(p.text())) {
            Self::work(text)
        } else {
            Self::plain(text)
        }
    }

    /// What an error keeps: the reason in it, met by the steps its context names. An error that
    /// carries none (a lock not had, a git that failed) is plain.
    pub fn of_error(e: &anyhow::Error) -> Self {
        let text = format!("{e:#}");
        let Some(keep) = e.downcast_ref::<Keep>() else {
            return Self::plain(text);
        };
        let steps = text.strip_suffix(keep.text.as_str()).unwrap_or_default();
        keep.clone().within(steps)
    }

    /// The same reason and its evidence (`EVIDENCE`).
    pub fn seen_now(self, evidence: &str) -> Self {
        Keep {
            text: format!("{}{EVIDENCE}{evidence}", self.text),
            fixed: Some(self.text.into()),
            ..self
        }
    }

    /// `seen_now`, with evidence that stays on this machine (#3133): the name of a file that is
    /// more likely a person's than an agent's.
    pub fn seen_here(self, evidence: &str) -> Self {
        Keep {
            private: true,
            ..self.seen_now(evidence)
        }
    }

    /// The text for whoever is not on this machine.
    pub fn sent(&self) -> &str {
        if self.private {
            self.reason()
        } else {
            &self.text
        }
    }

    /// Two reasons that both hold: the graver class, both texts, and an episode of their reasons
    /// without the evidence.
    pub fn and(self, other: Self) -> Self {
        let class = match self.class {
            Class::Work => Class::Work,
            _ => other.class,
        };
        let stable = format!("{}; {}", self.reason(), other.reason());
        Keep {
            private: self.private || other.private,
            ..Self::new(class, format!("{self}; {other}")).stable(stable)
        }
    }

    /// The same reason with `end` after it, e.g. what was not done.
    pub fn then(self, end: &str) -> Self {
        Keep {
            text: format!("{}{end}", self.text),
            unreadable: self.unreadable.map(|u| format!("{u}{end}").into()),
            ..self
        }
    }

    /// The same reason with `stable` naming the episode.
    pub fn stable(mut self, stable: impl Into<Box<str>>) -> Self {
        self.stable = Some(stable.into());
        self
    }

    /// The same reason found inside something, or by a step that `prefix` names.
    pub fn within(self, prefix: &str) -> Self {
        // `stable` goes, and with it the only short form two joined reasons have.
        let short = match self.private {
            true => Some(self.reason().into()),
            false => self.fixed,
        };
        Keep {
            // What is expected of the thing itself is news of a step that failed on it.
            class: match self.class {
                Class::Quiet => Class::Plain,
                class => class,
            },
            text: format!("{prefix}{}", self.text),
            stable: None,
            fixed: short.map(|f: Box<str>| format!("{prefix}{f}").into()),
            failed: None,
            ..self
        }
    }

    /// The same reason, met while the thing was being removed.
    pub fn remove_failed(self) -> Self {
        const FAILED: &str = "remove failed: ";
        let stable = self.failed.as_ref();
        let stable = stable.map(|head| format!("{FAILED}{head}").into());
        Keep {
            stable,
            ..self.within(FAILED)
        }
    }

    /// The same reason, its work written out to `notes` first.
    pub fn saved_in(self, notes: &str) -> Self {
        Keep {
            stable: Some(self.reason().into()),
            text: format!("{}; its work is in {notes}", self.text),
            ..self
        }
    }

    pub fn class(&self) -> Class {
        self.class
    }

    /// The reason without the evidence around it, which is no new episode.
    pub fn reason(&self) -> &str {
        let fixed = self.stable.as_deref().or(self.fixed.as_deref());
        fixed.unwrap_or(&self.text)
    }

    /// What the dedupe key names.
    pub fn episode(&self) -> &str {
        self.unreadable.as_deref().unwrap_or(self.reason())
    }
}

impl std::fmt::Display for Keep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Keep {}

/// A test reads the text as a string.
#[cfg(test)]
impl std::ops::Deref for Keep {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
impl<T: AsRef<str> + ?Sized> PartialEq<T> for Keep {
    fn eq(&self, other: &T) -> bool {
        self.text == other.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hooks_words_are_classed_by_the_phrases_they_share_with_the_sweep() {
        for (why, class) in [
            ("/w has 2 uncommitted changes; nothing removed", Class::Work),
            ("a submodule with uncommitted or unpushed work", Class::Work),
            ("2 commits of /w only a reflog holds", Class::Work),
            ("work inside s, which a patch cannot carry", Class::Work),
            ("/w has commits on no branch", Class::Work),
            ("1 commit of /w on no remote", Class::Work),
            ("in /w: unproven: unreadable /w/db: x", Class::Unreadable),
            ("unproven: git could not name its modules dir", Class::Plain),
            ("/w still has processes in it ([4])", Class::Plain),
        ] {
            assert_eq!(Keep::hook_said(why).class(), class, "{why}");
        }
    }

    /// #3133: however a reason is wrapped, what it saw on this machine is not sent.
    #[test]
    fn what_is_seen_here_is_never_sent() {
        let here = || Keep::plain("files beside").seen_here("plan.docx");
        let other = || Keep::plain("dirty").seen_now("1 file");
        for (keep, sent) in [
            (here(), "files beside"),
            (here().and(other()), "files beside; dirty"),
            (other().and(here()), "dirty; files beside"),
            (here().within("in /w: "), "in /w: files beside"),
            (here().then("; left"), "files beside"),
            (here().remove_failed(), "remove failed: files beside"),
            (here().saved_in("/p"), "files beside"),
            (
                here().and(other()).within("in /w: "),
                "in /w: files beside; dirty",
            ),
            (
                here().and(other()).remove_failed(),
                "remove failed: files beside; dirty",
            ),
        ] {
            assert!(keep.to_string().contains("plan.docx"), "{keep}");
            assert_eq!(keep.sent(), sent);
        }
        assert_eq!(other().sent(), "dirty. Seen now: 1 file");
    }

    #[test]
    fn a_wrapper_keeps_the_class_and_names_the_episode() {
        let git = Keep::git(&["status"], "git status: fatal: x".into());
        let unreadable = Keep::hook_said("in /w: unproven: unreadable /w/db: x");
        for (keep, class, text, episode) in [
            (
                Keep::pr_lookup_failed("gh: x").saved_in("/p"),
                Class::Work,
                "unpushed; PR lookup failed: gh: x; its work is in /p",
                "unpushed; PR lookup failed",
            ),
            (
                git.clone(),
                Class::Plain,
                "git status: fatal: x",
                "git status: fatal: x",
            ),
            (
                git.remove_failed(),
                Class::Plain,
                "remove failed: git status: fatal: x",
                "remove failed: git status",
            ),
            (
                unreadable.remove_failed().saved_in("/p"),
                Class::Unreadable,
                "remove failed: in /w: unproven: unreadable /w/db: x; its work is in /p",
                "unproven: unreadable /w/db: x",
            ),
            (
                Keep::work("unpushed").within("submodule s: "),
                Class::Work,
                "submodule s: unpushed",
                "submodule s: unpushed",
            ),
            (
                Keep::quiet("down only 4m").remove_failed(),
                Class::Plain,
                "remove failed: down only 4m",
                "remove failed: down only 4m",
            ),
        ] {
            assert_eq!(keep.class(), class, "{text}");
            assert_eq!(keep.to_string(), text);
            assert_eq!(keep.episode(), episode);
        }
    }
}
