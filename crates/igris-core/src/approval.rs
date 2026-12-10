//! Approval records inside a task's report (M2 slice 1; design: `docs/specs/2026-12-09-approvals-m2.md`).
//!
//! An approval is one yes about one exact artifact: it names what it covers, the artifact it is
//! bound to, how IGris came to see it (`Method`: what was observed, never who the person is), and
//! when it stops being valid. The records are an ordered list that is only added to: a change of
//! state is a new `Transition`, an entry is never rewritten. This is application history, not a
//! tamper-resistant log: a process running as the owner can edit the report.
//!
//! Time: expiry is judged by the wall clock, raised to the newest time already written in the list
//! (`effective_now`). A clock set back before anything was recorded about an approval cannot be
//! seen: the first record that carries a time is the floor. Limit, not a promise.
//!
//! This module only defines the records, the rules for adding to them and the validity check. Nothing
//! calls it yet: `igris merge` and `igris run` start to use it in slices 2 and 3. A report with no
//! record reads as `legacy_unknown` and `unbound_legacy` (`legacy_view`): an old boolean flag cannot
//! say who passed it, and no migration rewrites old reports.
use serde::{Deserialize, Serialize};

/// How long a Start approval lasts, from issue until the task starts.
pub const START_TTL: u64 = 24 * 60 * 60;
/// How long a Land approval confirmed on the keyboard lasts, from the confirmation until the merge claims it.
pub const KEYBOARD_LAND_TTL: u64 = 60 * 60;
/// How long a remote signing request lasts.
pub const REMOTE_TTL: u64 = 10 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// May this task begin?
    Start,
    /// May this commit go onto this branch?
    Land,
}

/// What IGris saw, not who the person is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// An argument (`--approved`) was passed.
    Flag,
    /// Home's confirm box was answered (still only a terminal).
    HomeConfirmation,
    /// A signed request (the remote design).
    Signed,
    /// The task needed no approval: written instead of a made-up yes.
    NoneRequired,
    /// A report written before records existed.
    LegacyUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    /// The record names the artifact and it was checked against it.
    Checked,
    /// An old boolean: bound to nothing.
    UnboundLegacy,
}

/// The longest lifetime an approval may have: a signed remote request 10 min, otherwise Start 24 h
/// and keyboard Land 1 h. `append` refuses a longer one.
pub fn ttl(kind: Kind, method: Method) -> u64 {
    match (kind, method) {
        (_, Method::Signed) => REMOTE_TTL,
        (Kind::Start, _) => START_TTL,
        (Kind::Land, _) => KEYBOARD_LAND_TTL,
    }
}

/// The digest of what a Start approval covers: the task text and the policy that held it.
pub fn start_subject(task_text: &str, policy: &str) -> String {
    crate::digest::fields_digest(&[("task", task_text), ("policy", policy)])
}

/// The digest of what a Land approval covers: the risky paths (as a set: sorted, each path one
/// field, so a path with a newline in it cannot pass for two) and the review and check evidence.
pub fn land_subject(risky_paths: &[String], review: &str, checks: &str) -> String {
    let mut paths: Vec<&str> = risky_paths.iter().map(String::as_str).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut fields: Vec<(&str, &str)> = paths.into_iter().map(|p| ("path", p)).collect();
    fields.push(("review", review));
    fields.push(("checks", checks));
    crate::digest::fields_digest(&fields)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// Unique in the report: transitions refer to it.
    pub id: String,
    pub kind: Kind,
    pub task: String,
    /// A stable repository id, not the folder name.
    pub repo: String,
    /// Land only: the full target ref.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    /// Land only: the tip of that ref the approval was given against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Land only: the full 40-hex head commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// A digest (`digest::fields_digest`) of the task text and the policy that mattered (Start), or of
    /// the sorted risky paths and the review and check evidence (Land).
    pub subject: String,
    pub method: Method,
    pub binding: Binding,
    pub issued_at: u64,
    pub expires_at: u64,
}

/// Where an approval is in its life. An approval with no transition is `Issued`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Issued,
    /// The merge intent is recorded; the outcome is not yet.
    Claimed,
    Succeeded,
    Failed,
    /// The process died after the ref may have moved and nothing can tell: a person inspects.
    Unknown,
}

/// What a claim writes before it acts, so that a crash can be reconciled and not repeated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub target_ref: String,
    pub expected_old_tip: String,
    pub intended_new_tip: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    /// The `id` of the approval.
    pub approval: String,
    /// `Claimed`, `Succeeded`, `Failed` or `Unknown` (`Issued` is the approval entry itself).
    pub phase: Phase,
    pub at: u64,
    /// Required on `Claimed` for a Land approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Record {
    Approval(Approval),
    Transition(Transition),
}

impl Record {
    fn at(&self) -> u64 {
        match self {
            Record::Approval(a) => a.issued_at,
            Record::Transition(t) => t.at,
        }
    }
}

/// Why a record cannot be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendError {
    DuplicateId(String),
    /// A Land approval must name the ref, the base tip and a 40-hex commit.
    IncompleteLand,
    /// A new approval is `Checked` and has a real method: legacy is only ever read, never written.
    NotCheckable,
    /// `expires_at` must be after `issued_at`.
    EmptyLifetime,
    UnknownApproval(String),
    /// The transition is not allowed from where the approval is.
    BadTransition {
        from: Phase,
        to: Phase,
    },
    /// A Land claim must record its intent first.
    MissingIntent,
    /// The intent names another ref or another expected old tip than the approval, or no full new tip.
    IntentMismatch,
    /// The lifetime is longer than `ttl` allows.
    TooLong,
    /// The approval had already expired when the claim was made.
    ExpiredClaim,
}

impl std::fmt::Display for AppendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(f, "approval {id} already exists"),
            Self::IncompleteLand => f.write_str("a Land approval must name the ref, the base tip and the 40-hex commit"),
            Self::NotCheckable => f.write_str("a new approval must be checked and must not be legacy"),
            Self::EmptyLifetime => f.write_str("an approval must expire after it is issued"),
            Self::UnknownApproval(id) => write!(f, "no approval {id}"),
            Self::BadTransition { from, to } => write!(f, "an approval cannot go from {from:?} to {to:?}"),
            Self::MissingIntent => f.write_str("a Land claim must record the target ref, the expected old tip and the intended new tip"),
            Self::IntentMismatch => f.write_str("the claim's intent is not for the ref and base tip that were approved"),
            Self::TooLong => f.write_str("an approval may not last longer than its kind allows"),
            Self::ExpiredClaim => f.write_str("the approval had expired when it was claimed"),
        }
    }
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The newest time in the list, or 0.
fn last_at(records: &[Record]) -> u64 {
    records.iter().map(Record::at).max().unwrap_or(0)
}

/// The time to judge expiry by: never earlier than the newest time already recorded, so a clock
/// that went backwards never extends an approval's life.
pub fn effective_now(records: &[Record], now: u64) -> u64 {
    now.max(last_at(records))
}

fn find<'a>(records: &'a [Record], id: &str) -> Option<&'a Approval> {
    records.iter().find_map(|r| match r {
        Record::Approval(a) if a.id == id => Some(a),
        _ => None,
    })
}

/// Where the approval `id` is: `Issued` until a transition says otherwise. `None` if there is none.
pub fn phase(records: &[Record], id: &str) -> Option<Phase> {
    find(records, id)?;
    Some(
        records
            .iter()
            .filter_map(|r| match r {
                Record::Transition(t) if t.approval == id => Some(t.phase),
                _ => None,
            })
            .next_back()
            .unwrap_or(Phase::Issued),
    )
}

/// Add a record. Only ever adds: nothing already in the list is changed. A record's time is never
/// earlier than the newest time in the list (an earlier clock reading is raised to it).
pub fn append(records: &mut Vec<Record>, mut record: Record) -> Result<(), AppendError> {
    let floor = last_at(records);
    match &mut record {
        Record::Approval(a) => {
            if find(records, &a.id).is_some() {
                return Err(AppendError::DuplicateId(a.id.clone()));
            }
            if a.binding != Binding::Checked || a.method == Method::LegacyUnknown {
                return Err(AppendError::NotCheckable);
            }
            if a.kind == Kind::Land
                && !(a.target_ref.as_deref().is_some_and(|r| !r.is_empty())
                    && a.base.as_deref().is_some_and(is_full_sha)
                    && a.commit.as_deref().is_some_and(is_full_sha))
            {
                return Err(AppendError::IncompleteLand);
            }
            let lifetime = a.expires_at.saturating_sub(a.issued_at);
            a.issued_at = a.issued_at.max(floor);
            a.expires_at = a.issued_at.saturating_add(lifetime);
            if lifetime == 0 {
                return Err(AppendError::EmptyLifetime);
            }
            if lifetime > ttl(a.kind, a.method) {
                return Err(AppendError::TooLong);
            }
        }
        Record::Transition(t) => {
            let from = phase(records, &t.approval)
                .ok_or_else(|| AppendError::UnknownApproval(t.approval.clone()))?;
            let allowed = matches!(
                (from, t.phase),
                (Phase::Issued, Phase::Claimed)
                    | (
                        Phase::Claimed,
                        Phase::Succeeded | Phase::Failed | Phase::Unknown
                    )
                    | (Phase::Unknown, Phase::Succeeded | Phase::Failed)
            );
            if !allowed {
                return Err(AppendError::BadTransition { from, to: t.phase });
            }
            t.at = t.at.max(floor);
            if t.phase == Phase::Claimed {
                let a = find(records, &t.approval).expect("phase() found it");
                if t.at >= a.expires_at {
                    return Err(AppendError::ExpiredClaim);
                }
                if a.kind == Kind::Land {
                    let i = t.intent.as_ref().ok_or(AppendError::MissingIntent)?;
                    if a.target_ref.as_deref() != Some(i.target_ref.as_str())
                        || a.base.as_deref() != Some(i.expected_old_tip.as_str())
                        || !is_full_sha(&i.intended_new_tip)
                    {
                        return Err(AppendError::IntentMismatch);
                    }
                }
            }
        }
    }
    records.push(record);
    Ok(())
}

/// What a report reads as for `kind`: the newest approval's method and binding, or, with none,
/// `legacy_unknown` and `unbound_legacy`.
pub fn legacy_view(records: &[Record], kind: Kind) -> (Method, Binding) {
    records
        .iter()
        .filter_map(|r| match r {
            Record::Approval(a) if a.kind == kind => Some((a.method, a.binding)),
            _ => None,
        })
        .next_back()
        .unwrap_or((Method::LegacyUnknown, Binding::UnboundLegacy))
}

/// What is true now, to be compared with what the approval names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub task: String,
    pub repo: String,
    /// The ref that would be updated (Land).
    pub target_ref: String,
    /// The tip of that ref now (Land).
    pub base: String,
    /// The task's head commit now (Land).
    pub commit: String,
    /// The digest of what the approval covers, computed the same way as when it was issued.
    pub subject: String,
    /// The review verdict is approve.
    pub review_approved: bool,
    /// The checks exited 0 for `commit`.
    pub checks_pass_for_commit: bool,
    /// The task is not stopped, failed or already merged.
    pub task_live: bool,
}

/// Why an approval cannot be used. Never "probably fine".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NoSuchApproval,
    WrongKind,
    /// Already claimed and the outcome is not known: a person inspects.
    InFlight,
    /// Already used: it succeeded or failed.
    Used,
    Expired,
    TaskChanged,
    RepoChanged,
    RefChanged,
    BaseChanged,
    CommitChanged,
    /// The task text or policy (Start), or the risky paths and evidence (Land), changed.
    SubjectChanged,
    ReviewNotApproved,
    ChecksNotPassing,
    TaskNotLive,
    /// The list itself is not one `append` could have written (a duplicate id, a transition out of
    /// order, a lifetime too long): nothing in it is trusted.
    Malformed,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoSuchApproval => "there is no such approval",
            Self::WrongKind => "this approval is for something else (a Start approval does not cover Land)",
            Self::InFlight => "this approval was claimed and the outcome is not known: inspect before doing anything",
            Self::Used => "this approval was already used",
            Self::Expired => "this approval has expired",
            Self::TaskChanged => "the task is not the one that was approved",
            Self::RepoChanged => "the repository is not the one that was approved",
            Self::RefChanged => "the target ref is not the one that was approved",
            Self::BaseChanged => "the base moved since it was approved",
            Self::CommitChanged => "the commit is not the one that was approved",
            Self::SubjectChanged => "what was approved (the task text, the policy, the risky paths or the evidence) has changed",
            Self::ReviewNotApproved => "the review is not an approval",
            Self::ChecksNotPassing => "the checks do not pass for this commit",
            Self::TaskNotLive => "the task is stopped, failed or already merged",
            Self::Malformed => "the approval records are not in a valid order: inspect the report",
        })
    }
}

/// Whether the list is one `append` could have written: replaying it entry by entry succeeds. A
/// report read from disk is edited text, so this is checked before anything in it is believed.
pub fn well_formed(records: &[Record]) -> bool {
    let mut replay = Vec::with_capacity(records.len());
    records
        .iter()
        .all(|r| append(&mut replay, r.clone()).is_ok())
}

/// Why a claim was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    Refused(Refusal),
    Invalid(AppendError),
}

/// Claim approval `id`: check it (`validate`) and record the claim with its intent, as one step. The
/// caller holds the task's lock (`store::update_report`) so nothing changes in between. Writes
/// nothing when it returns an error.
pub fn claim(
    records: &mut Vec<Record>,
    id: &str,
    kind: Kind,
    facts: &Facts,
    now: u64,
    intent: Option<Intent>,
) -> Result<(), ClaimError> {
    validate(records, id, kind, facts, now).map_err(ClaimError::Refused)?;
    let at = effective_now(records, now);
    append(
        records,
        Record::Transition(Transition {
            approval: id.into(),
            phase: Phase::Claimed,
            at,
            intent,
            note: None,
        }),
    )
    .map_err(ClaimError::Invalid)
}

/// Whether approval `id` of `kind` may be used now. `now` is raised to the newest recorded time
/// (`effective_now`), and `now >= expires_at` is expired. A later approval never revives an older
/// one: each is judged by its own id.
pub fn validate<'a>(
    records: &'a [Record],
    id: &str,
    kind: Kind,
    facts: &Facts,
    now: u64,
) -> Result<&'a Approval, Refusal> {
    if !well_formed(records) {
        return Err(Refusal::Malformed);
    }
    let a = find(records, id).ok_or(Refusal::NoSuchApproval)?;
    if a.kind != kind {
        return Err(Refusal::WrongKind);
    }
    match phase(records, id) {
        Some(Phase::Claimed | Phase::Unknown) => return Err(Refusal::InFlight),
        Some(Phase::Succeeded | Phase::Failed) => return Err(Refusal::Used),
        _ => {}
    }
    if effective_now(records, now) >= a.expires_at {
        return Err(Refusal::Expired);
    }
    if a.task != facts.task {
        return Err(Refusal::TaskChanged);
    }
    if a.repo != facts.repo {
        return Err(Refusal::RepoChanged);
    }
    if kind == Kind::Land {
        if a.target_ref.as_deref() != Some(facts.target_ref.as_str()) {
            return Err(Refusal::RefChanged);
        }
        if a.base.as_deref() != Some(facts.base.as_str()) {
            return Err(Refusal::BaseChanged);
        }
        if a.commit.as_deref() != Some(facts.commit.as_str()) {
            return Err(Refusal::CommitChanged);
        }
    }
    if a.subject != facts.subject {
        return Err(Refusal::SubjectChanged);
    }
    if kind == Kind::Land {
        if !facts.review_approved {
            return Err(Refusal::ReviewNotApproved);
        }
        if !facts.checks_pass_for_commit {
            return Err(Refusal::ChecksNotPassing);
        }
    }
    if !facts.task_live {
        return Err(Refusal::TaskNotLive);
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    const C1: &str = "1111111111111111111111111111111111111111";
    const C2: &str = "2222222222222222222222222222222222222222";
    const B1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const REF: &str = "refs/heads/main";

    fn land_subject(paths: &[&str], review: &str, checks: &str) -> String {
        let p: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
        super::land_subject(&p, review, checks)
    }

    fn land(id: &str, at: u64) -> Approval {
        Approval {
            id: id.into(),
            kind: Kind::Land,
            task: "t1-1".into(),
            repo: "repo-1".into(),
            target_ref: Some(REF.into()),
            base: Some(B1.into()),
            commit: Some(C1.into()),
            subject: land_subject(&[".env", "a.rs"], "approve", "exit 0"),
            method: Method::HomeConfirmation,
            binding: Binding::Checked,
            issued_at: at,
            expires_at: at + KEYBOARD_LAND_TTL,
        }
    }

    fn start(id: &str, at: u64) -> Approval {
        Approval {
            id: id.into(),
            kind: Kind::Start,
            target_ref: None,
            base: None,
            commit: None,
            subject: start_subject("add a login page", "risky: high"),
            method: Method::Flag,
            expires_at: at + START_TTL,
            ..land(id, at)
        }
    }

    fn facts() -> Facts {
        Facts {
            task: "t1-1".into(),
            repo: "repo-1".into(),
            target_ref: REF.into(),
            base: B1.into(),
            commit: C1.into(),
            subject: land_subject(&[".env", "a.rs"], "approve", "exit 0"),
            review_approved: true,
            checks_pass_for_commit: true,
            task_live: true,
        }
    }

    fn with(a: Approval) -> Vec<Record> {
        let mut r = vec![];
        append(&mut r, Record::Approval(a)).unwrap();
        r
    }

    fn claimed(id: &str, at: u64) -> Record {
        Record::Transition(Transition {
            approval: id.into(),
            phase: Phase::Claimed,
            at,
            intent: Some(Intent {
                target_ref: REF.into(),
                expected_old_tip: B1.into(),
                intended_new_tip: C1.into(),
            }),
            note: None,
        })
    }

    fn to(id: &str, phase: Phase, at: u64) -> Record {
        Record::Transition(Transition {
            approval: id.into(),
            phase,
            at,
            intent: None,
            note: None,
        })
    }

    fn ok(r: &[Record], f: &Facts) -> Result<(), Refusal> {
        validate(r, "a1", Kind::Land, f, 1_100).map(|_| ())
    }

    #[test]
    fn a_matching_land_approval_is_valid() {
        assert_eq!(ok(&with(land("a1", 1_000)), &facts()), Ok(()));
    }

    // One test per thing that invalidates a Land approval, as the M2 exit asks.
    #[test]
    fn a_changed_commit_invalidates_it() {
        let f = Facts {
            commit: C2.into(),
            ..facts()
        };
        assert_eq!(
            ok(&with(land("a1", 1_000)), &f),
            Err(Refusal::CommitChanged)
        );
    }

    #[test]
    fn a_moved_base_invalidates_it() {
        let f = Facts {
            base: B2.into(),
            ..facts()
        };
        assert_eq!(ok(&with(land("a1", 1_000)), &f), Err(Refusal::BaseChanged));
    }

    #[test]
    fn a_changed_risky_path_set_invalidates_it() {
        let f = Facts {
            subject: land_subject(&[".env", "a.rs", ".github/x.yml"], "approve", "exit 0"),
            ..facts()
        };
        assert_eq!(
            ok(&with(land("a1", 1_000)), &f),
            Err(Refusal::SubjectChanged)
        );
        // The same paths in another order are the same set.
        let same = Facts {
            subject: land_subject(&["a.rs", ".env"], "approve", "exit 0"),
            ..facts()
        };
        assert_eq!(ok(&with(land("a1", 1_000)), &same), Ok(()));
    }

    #[test]
    fn changed_evidence_invalidates_it() {
        let f = Facts {
            subject: land_subject(&[".env", "a.rs"], "approve", "exit 1"),
            ..facts()
        };
        assert_eq!(
            ok(&with(land("a1", 1_000)), &f),
            Err(Refusal::SubjectChanged)
        );
    }

    #[test]
    fn a_changed_task_text_or_policy_invalidates_a_start_approval() {
        let r = with(start("a1", 1_000));
        let same = Facts {
            subject: start_subject("add a login page", "risky: high"),
            ..facts()
        };
        assert!(validate(&r, "a1", Kind::Start, &same, 1_100).is_ok());
        for (task, policy) in [
            ("add a login page now", "risky: high"),
            ("add a login page", "risky: low"),
        ] {
            let f = Facts {
                subject: start_subject(task, policy),
                ..facts()
            };
            assert_eq!(
                validate(&r, "a1", Kind::Start, &f, 1_100),
                Err(Refusal::SubjectChanged),
                "{task} / {policy}"
            );
        }
    }

    #[test]
    fn another_task_repository_or_ref_invalidates_it() {
        let r = with(land("a1", 1_000));
        assert_eq!(
            ok(
                &r,
                &Facts {
                    task: "t1-2".into(),
                    ..facts()
                }
            ),
            Err(Refusal::TaskChanged)
        );
        assert_eq!(
            ok(
                &r,
                &Facts {
                    repo: "repo-2".into(),
                    ..facts()
                }
            ),
            Err(Refusal::RepoChanged)
        );
        assert_eq!(
            ok(
                &r,
                &Facts {
                    target_ref: "refs/heads/dev".into(),
                    ..facts()
                }
            ),
            Err(Refusal::RefChanged)
        );
    }

    #[test]
    fn a_review_that_is_not_approve_checks_that_do_not_pass_or_a_stopped_task_invalidate_it() {
        let r = with(land("a1", 1_000));
        assert_eq!(
            ok(
                &r,
                &Facts {
                    review_approved: false,
                    ..facts()
                }
            ),
            Err(Refusal::ReviewNotApproved)
        );
        assert_eq!(
            ok(
                &r,
                &Facts {
                    checks_pass_for_commit: false,
                    ..facts()
                }
            ),
            Err(Refusal::ChecksNotPassing)
        );
        assert_eq!(
            ok(
                &r,
                &Facts {
                    task_live: false,
                    ..facts()
                }
            ),
            Err(Refusal::TaskNotLive)
        );
    }

    #[test]
    fn expiry_is_checked_at_the_claim_and_the_end_time_is_expired() {
        let r = with(land("a1", 1_000));
        let end = 1_000 + KEYBOARD_LAND_TTL;
        assert!(validate(&r, "a1", Kind::Land, &facts(), end - 1).is_ok());
        assert_eq!(
            validate(&r, "a1", Kind::Land, &facts(), end),
            Err(Refusal::Expired)
        );
        assert_eq!(
            validate(&r, "a1", Kind::Land, &facts(), end + 1),
            Err(Refusal::Expired)
        );
    }

    #[test]
    fn a_clock_that_went_backwards_never_extends_an_approval() {
        let mut r = with(land("a1", 1_000));
        // A later approval was recorded at 1_000 + 2 h: the list has seen that time.
        append(&mut r, Record::Approval(land("a2", 1_000 + 2 * 3_600))).unwrap();
        // The clock now reads 1_500, before a1 expired (at 4_600), but the list has seen 8_200.
        assert_eq!(
            validate(&r, "a1", Kind::Land, &facts(), 1_500),
            Err(Refusal::Expired)
        );
        assert_eq!(effective_now(&r, 1_500), 8_200);
    }

    #[test]
    fn an_approval_is_used_once() {
        for (phase, want) in [
            (Phase::Claimed, Refusal::InFlight),
            (Phase::Unknown, Refusal::InFlight),
            (Phase::Succeeded, Refusal::Used),
            (Phase::Failed, Refusal::Used),
        ] {
            let mut r = with(land("a1", 1_000));
            append(&mut r, claimed("a1", 1_010)).unwrap();
            if phase != Phase::Claimed {
                if phase != Phase::Unknown {
                    append(&mut r, to("a1", phase, 1_020)).unwrap();
                } else {
                    append(&mut r, to("a1", Phase::Unknown, 1_020)).unwrap();
                }
            }
            assert_eq!(ok(&r, &facts()), Err(want), "{phase:?}");
        }
    }

    #[test]
    fn a_wrong_kind_a_legacy_record_or_a_missing_one_is_refused() {
        let s = with(start("a1", 1_000));
        // A Start approval never covers Land (decision 0020), and the other way round.
        assert_eq!(
            validate(&s, "a1", Kind::Land, &facts(), 1_100),
            Err(Refusal::WrongKind)
        );
        let l = with(land("a1", 1_000));
        assert_eq!(
            validate(&l, "a1", Kind::Start, &facts(), 1_100),
            Err(Refusal::WrongKind)
        );
        assert_eq!(
            validate(&l, "nope", Kind::Land, &facts(), 1_100),
            Err(Refusal::NoSuchApproval)
        );
        // A record that says legacy was not written by IGris and names nothing to check.
        let mut legacy = land("a1", 1_000);
        legacy.method = Method::LegacyUnknown;
        legacy.binding = Binding::UnboundLegacy;
        let r = vec![Record::Approval(legacy)];
        assert_eq!(
            validate(&r, "a1", Kind::Land, &facts(), 1_100),
            Err(Refusal::Malformed)
        );
    }

    #[test]
    fn a_later_approval_does_not_revive_an_older_one() {
        let mut r = with(land("a1", 1_000));
        let moved = Facts {
            commit: C2.into(),
            ..facts()
        };
        assert_eq!(
            validate(&r, "a1", Kind::Land, &moved, 1_100),
            Err(Refusal::CommitChanged)
        );
        let mut second = land("a2", 1_050);
        second.commit = Some(C2.into());
        append(&mut r, Record::Approval(second)).unwrap();
        assert_eq!(
            validate(&r, "a1", Kind::Land, &moved, 1_100),
            Err(Refusal::CommitChanged)
        );
        assert!(validate(&r, "a2", Kind::Land, &moved, 1_100).is_ok());
    }

    #[test]
    fn the_lifetimes_are_24_hours_1_hour_and_10_minutes_and_a_longer_one_is_refused() {
        assert_eq!(ttl(Kind::Start, Method::Flag), 86_400);
        assert_eq!(ttl(Kind::Land, Method::HomeConfirmation), 3_600);
        assert_eq!(ttl(Kind::Land, Method::Flag), 3_600);
        assert_eq!(ttl(Kind::Land, Method::Signed), 600);
        assert_eq!(ttl(Kind::Start, Method::Signed), 600);
        let mut r = vec![];
        let mut a = land("a1", 1_000);
        a.expires_at = 1_000 + KEYBOARD_LAND_TTL + 1;
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::TooLong)
        );
        let mut a = land("a1", 1_000);
        a.method = Method::Signed;
        assert_eq!(
            append(&mut r, Record::Approval(a.clone())),
            Err(AppendError::TooLong)
        );
        a.expires_at = 1_000 + REMOTE_TTL;
        assert_eq!(append(&mut r, Record::Approval(a)), Ok(()));
        let mut s = start("s1", 1_000);
        s.expires_at += 1;
        assert_eq!(
            append(&mut r, Record::Approval(s)),
            Err(AppendError::TooLong)
        );
    }

    /// The claim is made against the approval's own ref and base tip, and not after it expired.
    #[test]
    fn a_claim_is_for_the_approved_ref_and_base_and_not_after_expiry() {
        let claim_with = |i: Option<Intent>, at| {
            let mut r = with(land("a1", 1_000));
            append(
                &mut r,
                Record::Transition(Transition {
                    approval: "a1".into(),
                    phase: Phase::Claimed,
                    at,
                    intent: i,
                    note: None,
                }),
            )
        };
        let good = Intent {
            target_ref: REF.into(),
            expected_old_tip: B1.into(),
            intended_new_tip: C1.into(),
        };
        assert_eq!(claim_with(Some(good.clone()), 1_010), Ok(()));
        assert_eq!(claim_with(None, 1_010), Err(AppendError::MissingIntent));
        let other_ref = Intent {
            target_ref: "refs/heads/dev".into(),
            ..good.clone()
        };
        assert_eq!(
            claim_with(Some(other_ref), 1_010),
            Err(AppendError::IntentMismatch)
        );
        let other_old = Intent {
            expected_old_tip: B2.into(),
            ..good.clone()
        };
        assert_eq!(
            claim_with(Some(other_old), 1_010),
            Err(AppendError::IntentMismatch)
        );
        let short_new = Intent {
            intended_new_tip: "abc".into(),
            ..good.clone()
        };
        assert_eq!(
            claim_with(Some(short_new), 1_010),
            Err(AppendError::IntentMismatch)
        );
        let end = 1_000 + KEYBOARD_LAND_TTL;
        assert_eq!(claim_with(Some(good.clone()), end - 1), Ok(()));
        assert_eq!(
            claim_with(Some(good.clone()), end),
            Err(AppendError::ExpiredClaim)
        );
        assert_eq!(
            claim_with(Some(good), end + 500),
            Err(AppendError::ExpiredClaim)
        );
    }

    /// `claim` checks and records in one step, and writes nothing when it refuses.
    #[test]
    fn claim_checks_and_records_in_one_step_and_a_second_claim_is_refused() {
        let good = Intent {
            target_ref: REF.into(),
            expected_old_tip: B1.into(),
            intended_new_tip: C2.into(),
        };
        let mut r = with(land("a1", 1_000));
        let moved = Facts {
            base: B2.into(),
            ..facts()
        };
        assert_eq!(
            claim(&mut r, "a1", Kind::Land, &moved, 1_100, Some(good.clone())),
            Err(ClaimError::Refused(Refusal::BaseChanged))
        );
        assert_eq!(r.len(), 1, "a refused claim wrote something");
        claim(
            &mut r,
            "a1",
            Kind::Land,
            &facts(),
            1_100,
            Some(good.clone()),
        )
        .unwrap();
        assert_eq!(phase(&r, "a1"), Some(Phase::Claimed));
        let Record::Transition(t) = &r[1] else {
            panic!()
        };
        assert_eq!(t.at, 1_100);
        assert_eq!(
            claim(&mut r, "a1", Kind::Land, &facts(), 1_101, Some(good)),
            Err(ClaimError::Refused(Refusal::InFlight))
        );
        assert_eq!(r.len(), 2);
    }

    /// A list read from disk that `append` could not have written is not believed: a duplicate id
    /// must not reset a used approval, and a transition out of order must not hide one.
    #[test]
    fn a_list_that_append_could_not_have_written_is_refused() {
        let mut used = with(land("a1", 1_000));
        append(&mut used, claimed("a1", 1_010)).unwrap();
        append(&mut used, to("a1", Phase::Succeeded, 1_020)).unwrap();
        assert_eq!(ok(&used, &facts()), Err(Refusal::Used));
        // The same list with the approval repeated and a forged `issued` after it.
        let mut forged = used.clone();
        forged.push(Record::Approval(land("a1", 1_000)));
        forged.push(Record::Transition(Transition {
            approval: "a1".into(),
            phase: Phase::Issued,
            at: 1_030,
            intent: None,
            note: None,
        }));
        assert!(!well_formed(&forged));
        assert_eq!(ok(&forged, &facts()), Err(Refusal::Malformed));
        // A transition for an approval that is not there, and one that skips a state.
        assert!(!well_formed(&[to("zz", Phase::Claimed, 5)]));
        let skip = vec![
            Record::Approval(land("a1", 1_000)),
            to("a1", Phase::Succeeded, 1_010),
        ];
        assert!(!well_formed(&skip));
        assert!(well_formed(&used));
        assert!(well_formed(&[]));
    }

    #[test]
    fn a_path_with_a_newline_is_not_two_paths_and_the_set_is_order_free() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_ne!(
            land_subject(&["a", "b"], "approve", "exit 0"),
            land_subject(&["a\nb"], "approve", "exit 0")
        );
        assert_eq!(
            land_subject(&["b", "a"], "approve", "exit 0"),
            land_subject(&["a", "b", "a"], "approve", "exit 0")
        );
        assert_ne!(
            land_subject(&["a"], "approve", "exit 0"),
            land_subject(&["a"], "reject", "exit 0")
        );
        assert_ne!(start_subject("ab", "c"), start_subject("a", "bc"));
        let _ = p;
    }

    #[test]
    fn a_report_with_no_record_reads_as_legacy_and_a_start_does_not_make_land_checked() {
        assert_eq!(
            legacy_view(&[], Kind::Land),
            (Method::LegacyUnknown, Binding::UnboundLegacy)
        );
        assert_eq!(
            legacy_view(&[], Kind::Start),
            (Method::LegacyUnknown, Binding::UnboundLegacy)
        );
        let r = with(start("a1", 1_000));
        assert_eq!(
            legacy_view(&r, Kind::Start),
            (Method::Flag, Binding::Checked)
        );
        assert_eq!(
            legacy_view(&r, Kind::Land),
            (Method::LegacyUnknown, Binding::UnboundLegacy)
        );
    }

    #[test]
    fn what_may_be_added() {
        let mut r = with(land("a1", 1_000));
        assert_eq!(
            append(&mut r, Record::Approval(land("a1", 1_001))),
            Err(AppendError::DuplicateId("a1".into()))
        );
        let mut a = land("a3", 1_001);
        a.commit = Some("abc".into());
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::IncompleteLand)
        );
        let mut a = land("a3", 1_001);
        a.target_ref = None;
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::IncompleteLand)
        );
        let mut a = land("a3", 1_001);
        a.binding = Binding::UnboundLegacy;
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::NotCheckable)
        );
        let mut a = land("a3", 1_001);
        a.method = Method::LegacyUnknown;
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::NotCheckable)
        );
        let mut a = land("a3", 1_001);
        a.expires_at = a.issued_at;
        assert_eq!(
            append(&mut r, Record::Approval(a)),
            Err(AppendError::EmptyLifetime)
        );
        assert_eq!(
            append(&mut r, claimed("zz", 1_002)),
            Err(AppendError::UnknownApproval("zz".into()))
        );
        // A Start has no ref, base or commit and is complete.
        append(&mut r, Record::Approval(start("s1", 1_003))).unwrap();
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn the_order_of_states() {
        let mut r = with(land("a1", 1_000));
        let bad = |r: &mut Vec<Record>, p| append(r, to("a1", p, 1_050));
        // From Issued only a claim is allowed.
        for p in [
            Phase::Succeeded,
            Phase::Failed,
            Phase::Unknown,
            Phase::Issued,
        ] {
            assert!(
                matches!(bad(&mut r, p), Err(AppendError::BadTransition { .. })),
                "{p:?}"
            );
        }
        // A Land claim records its intent first.
        assert_eq!(bad(&mut r, Phase::Claimed), Err(AppendError::MissingIntent));
        append(&mut r, claimed("a1", 1_060)).unwrap();
        assert!(matches!(
            append(&mut r, claimed("a1", 1_061)),
            Err(AppendError::BadTransition { .. })
        ));
        append(&mut r, to("a1", Phase::Unknown, 1_070)).unwrap();
        // An unknown outcome can be settled by a person's check, once.
        append(&mut r, to("a1", Phase::Succeeded, 1_080)).unwrap();
        for p in [
            Phase::Claimed,
            Phase::Succeeded,
            Phase::Failed,
            Phase::Unknown,
        ] {
            assert!(
                matches!(bad(&mut r, p), Err(AppendError::BadTransition { .. })),
                "after the end: {p:?}"
            );
        }
        assert_eq!(phase(&r, "a1"), Some(Phase::Succeeded));
        assert_eq!(phase(&r, "nope"), None);
        // A Start claim needs no merge intent.
        let mut s = with(start("s1", 1_000));
        append(&mut s, to("s1", Phase::Claimed, 1_010)).unwrap();
    }

    #[test]
    fn records_are_only_added_and_time_never_goes_back() {
        let mut r = with(land("a1", 1_000));
        append(&mut r, claimed("a1", 1_500)).unwrap();
        let before = r.clone();
        // A transition stamped earlier than the newest record is raised to it.
        append(&mut r, to("a1", Phase::Succeeded, 900)).unwrap();
        assert_eq!(
            &r[..before.len()],
            &before[..],
            "an earlier entry was changed"
        );
        let Record::Transition(t) = &r[2] else {
            panic!()
        };
        assert_eq!(t.at, 1_500);
        // A new approval keeps its lifetime when its issue time is raised.
        let mut s = start("s1", 700);
        s.expires_at = 700 + 100;
        append(&mut r, Record::Approval(s)).unwrap();
        let Record::Approval(s) = &r[3] else { panic!() };
        assert_eq!((s.issued_at, s.expires_at), (1_500, 1_600));
    }

    #[test]
    fn the_records_have_the_documented_shape_and_round_trip() {
        let mut r = with(land("a1", 1_000));
        append(&mut r, claimed("a1", 1_010)).unwrap();
        let text = serde_json::to_string(&r).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v[0]["entry"], "approval");
        assert_eq!(v[0]["kind"], "land");
        assert_eq!(v[0]["ref"], REF);
        assert_eq!(v[0]["method"], "home_confirmation");
        assert_eq!(v[0]["binding"], "checked");
        assert_eq!(v[1]["entry"], "transition");
        assert_eq!(v[1]["phase"], "claimed");
        assert_eq!(v[1]["intent"]["expected_old_tip"], B1);
        assert_eq!(serde_json::from_str::<Vec<Record>>(&text).unwrap(), r);
        // A Start has no land fields in its JSON.
        let s = serde_json::to_value(with(start("s1", 1))).unwrap();
        assert!(s[0].get("ref").is_none() && s[0].get("commit").is_none());
    }
}
