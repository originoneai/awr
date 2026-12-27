//! Repository advice preserves the distinction between a workspace that
//! already contains the delivered target and an import that changes files.

/// Before first publication, the target may already contain a teammate's work.
pub(crate) const SUBMISSION_ACTION: &str = "Check the channel and Git target before publishing. \
    If it moved, verify the delivered commit. Where permitted, use a clean workspace already at that \
    commit. If blocked or separate review is required, stop and arrange a reviewed baseline task. \
    Otherwise, after fresh admission, replay only your in-scope changes and retest. \
    After settlement, use awr team submit-git for one local Git \
    artifact or submit a candidate and manifest through the authorized channel for independent review.";

macro_rules! revision_steps {
    () => {
        "Preserve your work and settle prior effects. Verify the delivered commit and current target \
         before the next coding execution begins. If the project permits, use an authorized clean \
         workspace already at that commit. Importing outside your scope is a scope violation. \
         If access is missing, the changes conflict or separate review is required, stop and arrange \
         a source-reviewed baseline task for the exact paths. Otherwise, in a new admitted execution \
         replay only your in-scope changes, check the diff against the target and retest. Settle \
         before publishing a new candidate and request fresh independent review."
    };
}

pub(crate) const TARGET_CHANGED_PREPARE_ACTION: &str = revision_steps!();

/// Next action of a rejected integration whose target moved, as shown by the integration
/// inspection to every authorized reader.
pub(crate) const TARGET_CHANGED_INSPECT_ACTION: &str = concat!(
    "The repository target changed. Use work.prepare to inspect responsibility and blockers. ",
    revision_steps!(),
    " Supervisors coordinate that revision; do not retry or finalize the rejected version."
);

/// Next action of the `IntegrationNotConfirmed` refusal whose reason is `integration_target_changed`:
/// the same order, followed by what completes the work.
pub(crate) const TARGET_CHANGED_COMPLETION_ACTION: &str = concat!(
    revision_steps!(),
    " Then prepare that candidate's integration, wait until it is confirmed and finalize. Do not \
     finalize the rejected version."
);

/// Next action in the work inbox of the developer who owns the rejected work. Inbox guidance is
/// bounded (one item must stay under 1000 bytes), so this is the short form of
/// [`TARGET_CHANGED_INSPECT_ACTION`]; the inspection carries the full text.
pub(crate) const TARGET_CHANGED_OWN_REJECTION_ACTION: &str = "Check the refusal. If the target moved, \
    resume your own session/claim and verify the delivered commit before the next coding execution begins. \
    Use an authorized clean workspace already there to avoid a scope violation. If restricted, coordinate \
    a reviewed baseline task. Otherwise replay only your in-scope changes in a new admitted execution, \
    retest and seek fresh review. The old approval cannot authorize changed content.";

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&str; 4] = [
        TARGET_CHANGED_PREPARE_ACTION,
        TARGET_CHANGED_INSPECT_ACTION,
        TARGET_CHANGED_OWN_REJECTION_ACTION,
        TARGET_CHANGED_COMPLETION_ACTION,
    ];

    #[test]
    fn every_text_puts_the_baseline_update_before_the_next_execution() {
        for text in ALL {
            let update = text
                .find("before the next coding execution begins")
                .expect("names the baseline update before coding begins");
            let execution = text
                .find("in a new admitted execution")
                .expect("then retests in a new admitted execution");
            assert!(
                update < execution,
                "update must precede the execution: {text}"
            );
            assert!(text.contains("scope violation"), "explains why: {text}");
            assert!(text.contains("clean workspace"));
            assert!(text.contains("replay only your in-scope changes"));
            assert!(text.contains("reviewed baseline task"));
        }
    }

    #[test]
    fn no_text_sends_the_update_into_an_admitted_execution() {
        for text in ALL {
            assert!(
                !text.contains("update against the current target"),
                "{text}"
            );
            assert!(
                !text.contains("revise in a new admitted execution"),
                "{text}"
            );
            assert!(!text.contains("rebuilds on the current target"), "{text}");
        }
    }

    #[test]
    fn the_wrapping_sentences_keep_their_stop_signs() {
        assert!(
            TARGET_CHANGED_INSPECT_ACTION.contains("do not retry or finalize the rejected version")
        );
        assert!(
            TARGET_CHANGED_OWN_REJECTION_ACTION
                .contains("old approval cannot authorize changed content")
        );
        assert!(TARGET_CHANGED_OWN_REJECTION_ACTION.contains("resume your own session/claim"));
        assert!(
            TARGET_CHANGED_COMPLETION_ACTION.contains("wait until it is confirmed and finalize")
        );
        assert!(
            TARGET_CHANGED_COMPLETION_ACTION.ends_with("Do not finalize the rejected version.")
        );
    }
}
