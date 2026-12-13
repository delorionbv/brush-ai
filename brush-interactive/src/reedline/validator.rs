use crate::{PlainTextInputFlag, refs};

pub(crate) struct ReedlineValidator<SE: brush_core::ShellExtensions> {
    pub shell: refs::ShellRef<SE>,
    pub plain_input: Option<PlainTextInputFlag>,
}

impl<SE: brush_core::ShellExtensions> reedline::Validator for ReedlineValidator<SE> {
    fn validate(&self, line: &str) -> reedline::ValidationResult {
        if self
            .plain_input
            .as_ref()
            .is_some_and(|flag| flag.should_treat_as_plain(line))
        {
            return reedline::ValidationResult::Complete;
        }

        if crate::completeness::needs_more_input(&self.shell, line) {
            reedline::ValidationResult::Incomplete
        } else {
            reedline::ValidationResult::Complete
        }
    }
}
