#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Idle,
    Running,
    Failed,
    Done,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum State {
    Idle,
    Running { attempt: u64 },
    Failed { attempt: u64, reason: String },
    Done { attempt: u64, rows: usize },
}

impl State {
    fn phase(&self) -> Phase {
        match self {
            Self::Idle => Phase::Idle,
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

fn move_state(from: State, to: State) -> Result<State, Refusal> {
    if let State::Running { attempt } = &from {
        let event_attempt = match &to {
            State::Failed { attempt, .. } | State::Done { attempt, .. } => Some(*attempt),
            State::Idle | State::Running { .. } => None,
        };
        if event_attempt.is_some_and(|event| event != *attempt) {
            return Err(Refusal {
                state: from,
                error: MoveError::Late,
            });
        }
    }
    if TRANSITIONS.contains(&(from.phase(), to.phase())) {
        Ok(to)
    } else {
        Err(Refusal {
            state: from,
            error: MoveError::Unlisted,
        })
    }
}

fn samples() -> Vec<State> {
    vec![
        State::Idle,
        State::Running { attempt: 1 },
        State::Failed {
            attempt: 1,
            reason: "timeout".into(),
        },
        State::Done {
            attempt: 1,
            rows: 3,
        },
    ]
}

#[test]
fn every_pair_follows_the_transition_table() {
    let legal = [
        (Phase::Idle, Phase::Running),
        (Phase::Running, Phase::Done),
        (Phase::Running, Phase::Failed),
        (Phase::Failed, Phase::Running),
        (Phase::Failed, Phase::Idle),
        (Phase::Done, Phase::Idle),
    ];
    for from in samples() {
        for to in samples() {
            let pair = (from.phase(), to.phase());
            match move_state(from.clone(), to.clone()) {
                Ok(got) => {
                    assert!(legal.contains(&pair), "{pair:?} succeeded unlisted");
                    assert_eq!(got, to);
                }
                Err(refusal) => {
                    assert!(!legal.contains(&pair), "{pair:?} was refused");
                    assert_eq!(refusal.error, MoveError::Unlisted);
                    assert_eq!(refusal.state, from);
                }
            }
        }
    }
}

#[test]
fn a_late_event_of_an_older_attempt_is_refused() {
    let mut state = State::Idle;
    for next in [
        State::Running { attempt: 1 },
        State::Failed {
            attempt: 1,
            reason: "timeout".into(),
        },
        State::Running { attempt: 2 },
    ] {
        state = move_state(state, next).expect("listed move");
    }
    for late in [
        State::Done {
            attempt: 1,
            rows: 3,
        },
        State::Failed {
            attempt: 1,
            reason: "timeout".into(),
        },
    ] {
        let refusal = move_state(state.clone(), late).expect_err("late event");
        assert_eq!(refusal.error, MoveError::Late);
        assert_eq!(refusal.state, state);
    }
}
