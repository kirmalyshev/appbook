#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Idle,
    Running,
    Failed,
    Done,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum State {
    Idle { last_attempt: u64 },
    Running { attempt: u64 },
    Failed { attempt: u64, reason: String },
    Done { attempt: u64, rows: usize },
}

impl State {
    fn phase(&self) -> Phase {
        match self {
            Self::Idle { .. } => Phase::Idle,
            Self::Running { .. } => Phase::Running,
            Self::Failed { .. } => Phase::Failed,
            Self::Done { .. } => Phase::Done,
        }
    }
}

const TRANSITIONS: &[(Phase, Phase)] = &[
    (Phase::Idle, Phase::Running),
    (Phase::Running, Phase::Done),
    (Phase::Running, Phase::Failed),
    (Phase::Failed, Phase::Running),
    (Phase::Failed, Phase::Idle),
    (Phase::Done, Phase::Idle),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MoveError {
    Unlisted,
    Late,
}

#[derive(Debug, Eq, PartialEq)]
struct Refusal {
    state: State,
    error: MoveError,
}

fn refuse(from: State, error: MoveError) -> Refusal {
    Refusal { state: from, error }
}

fn fresh_attempt(from: &State, to: &State) -> bool {
    match (from, to) {
        (State::Idle { last_attempt }, State::Running { attempt })
        | (
            State::Failed {
                attempt: last_attempt,
                ..
            },
            State::Running { attempt },
        ) => attempt > last_attempt,
        (State::Running { attempt }, State::Failed { attempt: event, .. })
        | (State::Running { attempt }, State::Done { attempt: event, .. }) => event == attempt,
        (State::Failed { attempt, .. }, State::Idle { last_attempt })
        | (State::Done { attempt, .. }, State::Idle { last_attempt }) => last_attempt == attempt,
        _ => true,
    }
}

fn move_state(from: State, to: State) -> Result<State, Refusal> {
    if !TRANSITIONS.contains(&(from.phase(), to.phase())) {
        return Err(refuse(from, MoveError::Unlisted));
    }
    if !fresh_attempt(&from, &to) {
        return Err(refuse(from, MoveError::Late));
    }
    Ok(to)
}

fn idle(last_attempt: u64) -> State {
    State::Idle { last_attempt }
}

fn running(attempt: u64) -> State {
    State::Running { attempt }
}

fn failed(attempt: u64) -> State {
    State::Failed {
        attempt,
        reason: "timeout".into(),
    }
}

fn done(attempt: u64) -> State {
    State::Done { attempt, rows: 3 }
}

fn samples() -> Vec<State> {
    vec![idle(1), running(2), failed(1), done(1)]
}

#[test]
fn unlisted_pairs_are_refused() {
    for from in samples() {
        for to in samples() {
            let pair = (from.phase(), to.phase());
            if TRANSITIONS.contains(&pair) {
                continue;
            }
            let refusal = move_state(from.clone(), to).expect_err("unlisted move");
            assert_eq!(refusal.error, MoveError::Unlisted, "{pair:?}");
            assert_eq!(refusal.state, from);
        }
    }
}

#[test]
fn listed_moves_accept_coherent_attempts() {
    for (from, to) in [
        (idle(0), running(1)),
        (running(1), done(1)),
        (running(1), failed(1)),
        (failed(1), running(2)),
        (failed(1), idle(1)),
        (done(1), idle(1)),
    ] {
        assert_eq!(
            move_state(from.clone(), to.clone()),
            Ok(to),
            "{from:?} must move"
        );
    }
}

#[test]
fn failed_does_not_retry_the_same_or_an_older_attempt() {
    let state = failed(2);
    for stale in [running(2), running(1)] {
        let refusal = move_state(state.clone(), stale).expect_err("stale retry");
        assert_eq!(refusal.error, MoveError::Late);
        assert_eq!(refusal.state, state);
    }
}

#[test]
fn idle_remembers_the_last_attempt() {
    let mut state = move_state(failed(2), idle(2)).expect("failed job can idle");
    for stale in [running(2), running(1)] {
        let refusal = move_state(state.clone(), stale).expect_err("stale retry");
        assert_eq!(refusal.error, MoveError::Late);
        assert_eq!(refusal.state, state);
    }
    state = move_state(state, running(3)).expect("a newer attempt can run");
    assert_eq!(state, running(3));
}

#[test]
fn a_late_event_of_an_older_attempt_is_refused() {
    let mut state = idle(0);
    for next in [running(1), failed(1), running(2)] {
        state = move_state(state, next).expect("listed move");
    }
    for late in [done(1), failed(1)] {
        let refusal = move_state(state.clone(), late).expect_err("late event");
        assert_eq!(refusal.error, MoveError::Late);
        assert_eq!(refusal.state, state);
    }
}
