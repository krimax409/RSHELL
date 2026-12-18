//! App search: name match first, then metadata; retries with the other keyboard layout
//! (typing "ntktuhfv" finds "Telegram", "ашкуащч" finds "Firefox").

use crate::apps::AppEntry;

const EN_KEYS: &str = "`qwertyuiop[]asdfghjkl;'zxcvbnm,.";
const RU_KEYS: &str = "ёйцукенгшщзхъфывапролджэячсмитьбю";

pub fn normalize(text: &str) -> String {
    text.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

pub struct SearchRow {
    name: String,
    words: Vec<String>,
    metadata: Vec<String>,
}

impl SearchRow {
    pub fn new(app: &AppEntry) -> Self {
        let name = normalize(&app.name);
        let words = name
            .split(|c: char| c.is_whitespace() || "._/()–—-".contains(c))
            .filter(|w| !w.is_empty())
            .map(String::from)
            .collect();
        let mut metadata = vec![app.id.to_lowercase()];
        metadata.extend(app.generic_name.iter().map(|s| normalize(s)));
        metadata.extend(app.comment.iter().map(|s| normalize(s)));
        metadata.extend(app.keywords.iter().map(|s| normalize(s)));
        metadata.extend(app.categories.iter().map(|s| normalize(s)));
        Self { name, words, metadata }
    }

    fn score(&self, needle: &str) -> Option<usize> {
        if self.name == needle {
            Some(0)
        } else if self.name.starts_with(needle) || self.words.iter().any(|w| w.starts_with(needle)) {
            Some(1)
        } else if self.name.contains(needle) {
            Some(2)
        } else if self.metadata.iter().any(|m| m.contains(needle)) {
            Some(3)
        } else {
            None
        }
    }
}

fn alternate_layout(text: &str) -> Option<String> {
    let latin = text.chars().any(|c| c.is_ascii_lowercase());
    let cyrillic = text.chars().any(|c| ('а'..='я').contains(&c) || c == 'ё');
    if latin == cyrillic {
        return None;
    }
    let (from, to): (Vec<char>, Vec<char>) = if latin {
        (EN_KEYS.chars().collect(), RU_KEYS.chars().collect())
    } else {
        (RU_KEYS.chars().collect(), EN_KEYS.chars().collect())
    };
    text.chars()
        .map(|c| match from.iter().position(|&f| f == c) {
            Some(i) => Some(to[i]),
            None if c.is_ascii_digit() || " _+-".contains(c) => Some(c),
            None => None,
        })
        .collect()
}

/// Returns indices into `rows`, best first; ties keep catalog (alphabetical) order.
pub fn search(rows: &[SearchRow], query: &str) -> Vec<usize> {
    let needle = normalize(query);
    if needle.is_empty() {
        return Vec::new();
    }
    let alternate = alternate_layout(&needle);
    let mut groups: [Vec<usize>; 8] = Default::default();
    for (i, row) in rows.iter().enumerate() {
        let score = row.score(&needle).or_else(|| {
            alternate
                .as_deref()
                .and_then(|alt| row.score(alt))
                .map(|s| s + 4)
        });
        if let Some(s) = score {
            groups[s].push(i);
        }
    }
    groups.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> AppEntry {
        AppEntry { id: id.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn description_matches_without_outranking_the_name() {
        let mut other = app("x", "Example");
        other.comment = Some("A camera utility".into());
        let primary = app("y", "Camera");
        let rows = [SearchRow::new(&other), SearchRow::new(&primary)];
        assert_eq!(search(&rows, " CAMera  "), vec![1, 0]);
        assert_eq!(search(&rows, "utility"), vec![0]);
    }

    #[test]
    fn ranks_and_switches_layout() {
        let apps = [app("org.telegram.desktop", "Telegram"), app("firefox", "Firefox"), app("x", "Text Editor")];
        let rows: Vec<_> = apps.iter().map(SearchRow::new).collect();
        assert_eq!(search(&rows, "te"), vec![0, 2]);
        assert_eq!(search(&rows, "еуд"), vec![0]); // "tel" typed in the Russian layout
        assert_eq!(search(&rows, "editor"), vec![2]);
        assert_eq!(search(&rows, "desktop"), vec![0]);
    }
}
