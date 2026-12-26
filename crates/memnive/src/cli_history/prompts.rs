//! Shared choices for the styled and numbered history prompts.
use super::{Result, cli_admin, cli_ui};
use std::io::{BufRead, Write};

pub(super) struct Prompts<'a> {
    pub input: &'a mut dyn BufRead,
    pub output: &'a mut dyn Write,
    pub styled: bool,
}

impl Prompts<'_> {
    pub fn line(&mut self, message: &str) -> Result<()> {
        if self.styled {
            return cli_ui::remark(message);
        }
        writeln!(self.output, "{}", cli_admin::text(message))?;
        Ok(())
    }

    fn read(&mut self, prompt: &str) -> Result<Option<String>> {
        write!(self.output, "{} ", cli_admin::text(prompt))?;
        self.output.flush()?;
        let mut answer = String::new();
        Ok((self.input.read_line(&mut answer)? != 0).then(|| answer.trim().to_owned()))
    }

    pub fn name(&mut self, default: &str) -> Result<Option<String>> {
        if self.styled {
            return cli_ui::input("New Scope name", Some(default)).map(Some);
        }
        Ok(self
            .read(&format!("New Scope name [{default}]:"))?
            .map(|name| {
                if name.is_empty() {
                    default.into()
                } else {
                    name
                }
            }))
    }

    pub fn confirm(&mut self) -> Result<bool> {
        const PROMPT: &str = "Import the selected history?";
        if self.styled {
            cli_ui::confirm(PROMPT, false)
        } else {
            Ok(self
                .read(&format!("{PROMPT} [y/N]"))?
                .is_some_and(|s| cli_admin::affirmative(&s)))
        }
    }

    pub fn one(
        &mut self,
        prompt: &str,
        labels: &[impl AsRef<str>],
        default: usize,
    ) -> Result<Option<usize>> {
        Ok(self
            .choose(prompt, labels, &[default], false)?
            .and_then(|v| v.first().copied()))
    }

    pub fn many(
        &mut self,
        prompt: &str,
        labels: &[impl AsRef<str>],
        defaults: &[usize],
    ) -> Result<Option<Vec<usize>>> {
        self.choose(prompt, labels, defaults, true)
    }

    fn choose(
        &mut self,
        prompt: &str,
        labels: &[impl AsRef<str>],
        defaults: &[usize],
        multiple: bool,
    ) -> Result<Option<Vec<usize>>> {
        if self.styled {
            let items = labels
                .iter()
                .enumerate()
                .map(|(i, label)| (i, label.as_ref().into(), String::new()))
                .collect::<Vec<_>>();
            return if multiple {
                let prompt = format!("{prompt} (Space selects, Enter continues)");
                cli_ui::multiselect(&prompt, &items, defaults.to_vec(), false).map(Some)
            } else {
                cli_ui::select(prompt, &items, defaults.first().copied()).map(|i| Some(vec![i]))
            };
        }
        self.line(prompt)?;
        for (i, label) in labels.iter().enumerate() {
            let mark = if defaults.contains(&i) {
                " [default]"
            } else {
                ""
            };
            self.line(&format!("  {}. {}{mark}", i + 1, label.as_ref()))?;
        }
        let hint = if multiple {
            "Numbers separated by commas, all, none, or q:"
        } else {
            "Number or q:"
        };
        while let Some(answer) = self.read(hint)? {
            if answer.is_empty() {
                return Ok(Some(defaults.to_vec()));
            }
            if answer.eq_ignore_ascii_case("q") {
                break;
            }
            if multiple && answer.eq_ignore_ascii_case("all") {
                return Ok(Some((0..labels.len()).collect()));
            }
            if multiple && answer.eq_ignore_ascii_case("none") {
                return Ok(Some(vec![]));
            }
            if let Some(numbers) = parse_numbers(&answer, labels.len(), multiple) {
                return Ok(Some(numbers));
            }
            self.line(&format!("Enter a selection from 1 to {}.", labels.len()))?;
        }
        Ok(None)
    }
}

fn parse_numbers(answer: &str, count: usize, multiple: bool) -> Option<Vec<usize>> {
    if answer.starts_with(',') || answer.ends_with(',') {
        return None;
    }
    let mut choices = Vec::new();
    let tokens = answer
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty());
    for token in tokens {
        if !token.bytes().all(|b| b.is_ascii_digit()) || (!multiple && !choices.is_empty()) {
            return None;
        }
        let number = token.parse::<usize>().ok()?;
        if !(1..=count).contains(&number) {
            return None;
        }
        if !choices.contains(&(number - 1)) {
            choices.push(number - 1);
        }
    }
    (!choices.is_empty()).then_some(choices)
}
