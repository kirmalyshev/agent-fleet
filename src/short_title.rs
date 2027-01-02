//! A task's title for a person (#3299): what will be true, on one line. A new one is refused over
//! `MOST` by the commands; the hub still takes what an older command writes, and a page shows an
//! older, longer one cut by the one rule here. The task's own page has it whole.

use anyhow::{Result, bail};

/// In letters, not bytes. One line of a computer's page, at most two of a phone's.
pub(crate) const MOST: usize = 60;

/// `title` of the task `id` as a list shows it, never more than `MOST` letters.
pub(crate) fn short(title: &str, id: &str) -> String {
    let title = title.trim();
    // A task made with no title has its id for one.
    if title.is_empty() || title == id {
        let slug = id.rsplit('/').next().unwrap_or(id);
        return cut(&format!("Task {slug}"));
    }
    cut(title)
}

/// At the last whole word that leaves room for the "…"; a single long word is cut inside.
fn cut(words: &str) -> String {
    if words.chars().count() <= MOST {
        return words.to_string();
    }
    let room: String = words.chars().take(MOST - 1).collect();
    // The word goes on behind the room, unless a space follows.
    let is_whole = words.chars().nth(MOST - 1).is_some_and(char::is_whitespace);
    let kept = match room.rfind(char::is_whitespace) {
        Some(at) if !is_whole => &room[..at],
        _ => &room,
    };
    format!("{}…", kept.trim_end())
}

/// What `task add` and `task rename` say to a title over `MOST`: nothing is written then.
pub(crate) fn refuse_long(title: &str) -> Result<()> {
    let long = title.trim().chars().count();
    if long > MOST {
        bail!(
            "the title has {long} characters, at most {MOST}. Say in it what will be true; put the \
             rest in the issue. Nothing written"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "task:recipes/1412";

    #[test]
    fn a_title_of_sixty_letters_stays_and_a_longer_one_ends_at_a_whole_word() {
        let sixty = format!("{} {}", "a".repeat(29), "é".repeat(30));
        assert_eq!(short(&sixty, ID), sixty);
        assert_eq!(
            short(&format!("{sixty}!"), ID),
            format!("{}…", "a".repeat(29))
        );
        let whole = format!("{} {} more", "a".repeat(28), "b".repeat(30));
        assert_eq!(
            short(&whole, ID),
            format!("{} {}…", "a".repeat(28), "b".repeat(30)),
            "the word that just fits is kept"
        );
        assert_eq!(short(&whole, ID).chars().count(), MOST);
        assert_eq!(short("  Bread is sold  ", ID), "Bread is sold");
    }

    #[test]
    fn one_long_word_is_cut_inside_and_no_letter_in_two() {
        assert_eq!(short(&"й".repeat(61), ID), format!("{}…", "й".repeat(59)));
    }

    #[test]
    fn a_title_that_is_only_the_id_names_the_task() {
        assert_eq!(short(ID, ID), "Task 1412");
        assert_eq!(short("", "task:recipes/price-list"), "Task price-list");
        assert_eq!(
            short("task:recipes/7", ID),
            "task:recipes/7",
            "another task's"
        );
    }

    #[test]
    fn a_new_title_over_sixty_is_refused_with_its_length() {
        assert!(refuse_long(&"é".repeat(60)).is_ok());
        let said = refuse_long(&"é".repeat(61)).unwrap_err().to_string();
        assert!(
            said.starts_with("the title has 61 characters, at most 60."),
            "{said}"
        );
    }
}
