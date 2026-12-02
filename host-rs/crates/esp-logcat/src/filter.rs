//! logcat-style filters: which lines to show.
//!
//! `TAG:L` shows a tag at level L or more severe; `*:L` is every tag not listed (default `*:V`);
//! a bare `TAG` is `TAG:V`; `S` or `N` silence. The exact tag wins over `*`, and the last of two
//! equal ones wins. Only lines with a tag and a level are filtered, and only on the display: the
//! statistics see every line. The shared cases are in `conformance/filter_cases.tsv`.

use std::fmt;

use logcat_wire::line::{Level, Line};

const LETTERS: &str = "V D I W E S N";

/// The least severe level that passes; `None` silences.
type Threshold = Option<Level>;

/// Which lines to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    default: Threshold,
    /// In the order of the last spec of each.
    tags: Vec<(String, Threshold)>,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            default: Some(Level::Verbose),
            tags: Vec::new(),
        }
    }
}

impl Filter {
    /// Builds a filter. An argument may hold several specs, separated by spaces.
    pub fn parse<S: AsRef<str>>(arguments: &[S]) -> Result<Self, FilterError> {
        let mut filter = Self::default();
        for argument in arguments {
            let argument = argument.as_ref();
            let mut empty = true;
            for spec in argument.split_whitespace() {
                empty = false;
                let (tag, threshold) = parse_spec(spec)?;
                if tag == "*" {
                    filter.default = threshold;
                } else {
                    filter.tags.retain(|(known, _)| known != tag);
                    filter.tags.push((tag.to_owned(), threshold));
                }
            }
            if empty {
                return Err(FilterError::new(argument, Problem::Empty));
            }
        }
        Ok(filter)
    }

    /// Whether every line passes.
    #[must_use]
    pub fn is_trivial(&self) -> bool {
        let verbose = Some(Level::Verbose);
        self.default == verbose && self.tags.iter().all(|(_, threshold)| *threshold == verbose)
    }

    /// Whether the line is shown.
    #[must_use]
    pub fn accepts(&self, line: &Line) -> bool {
        match line {
            Line::Log(line) => self.passes(&line.tag, line.level),
            Line::Idf(line) => self.passes(&line.tag, line.level),
            Line::Invalid { .. } | Line::Reply(_) | Line::Raw(_) => true,
        }
    }

    fn passes(&self, tag: &str, level: Level) -> bool {
        let threshold = self
            .tags
            .iter()
            .find(|(known, _)| known == tag)
            .map_or(self.default, |(_, threshold)| *threshold);
        // Level goes from the most severe to the least.
        threshold.is_some_and(|threshold| level <= threshold)
    }
}

/// The filter as specs: parsing them gives the same filter.
impl fmt::Display for Filter {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let default = (self.default != Some(Level::Verbose) || self.tags.is_empty())
            .then_some(("*", self.default));
        let tags = self
            .tags
            .iter()
            .map(|(tag, threshold)| (tag.as_str(), *threshold));
        for (index, (tag, threshold)) in default.into_iter().chain(tags).enumerate() {
            let space = if index == 0 { "" } else { " " };
            write!(out, "{space}{tag}:{}", threshold.map_or('S', Level::letter))?;
        }
        Ok(())
    }
}

fn parse_spec(spec: &str) -> Result<(&str, Threshold), FilterError> {
    let (tag, letter) = spec.rsplit_once(':').unwrap_or((spec, "V"));
    let problem = if tag.is_empty() {
        Problem::MissingTag
    } else if tag.contains(':') {
        Problem::Colon
    } else {
        match letter.to_ascii_uppercase().as_bytes() {
            b"S" | b"N" => return Ok((tag, None)),
            b"F" => Problem::Fatal,
            [letter] => match Level::from_letter(*letter) {
                Some(level) => return Ok((tag, Some(level))),
                None => Problem::Level,
            },
            _ => Problem::Level,
        }
    };
    Err(FilterError::new(spec, problem))
}

/// What is wrong with a spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Nothing in the argument.
    Empty,
    /// `:W`
    MissingTag,
    /// `a:b:W`
    Colon,
    /// Not a level.
    Level,
    /// adb's `F`, which ESP-IDF does not have.
    Fatal,
}

/// A spec that cannot be used. Its text is for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterError {
    spec: String,
    problem: Problem,
}

impl FilterError {
    fn new(spec: &str, problem: Problem) -> Self {
        Self {
            spec: spec.to_owned(),
            problem,
        }
    }

    /// What is wrong.
    #[must_use]
    pub fn problem(&self) -> Problem {
        self.problem
    }
}

impl std::error::Error for FilterError {}

impl fmt::Display for FilterError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "invalid filter '{}': ", self.spec)?;
        match self.problem {
            Problem::Empty => out.write_str("empty"),
            Problem::MissingTag => out.write_str("missing tag (use * for every tag)"),
            Problem::Colon => out.write_str("a tag cannot contain ':'"),
            Problem::Level => write!(out, "level must be one of {LETTERS}"),
            Problem::Fatal => out.write_str("ESP-IDF has no F (fatal) level; use E for errors"),
        }
    }
}
