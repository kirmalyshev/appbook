use regex::Regex;
use std::fs;
use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(name: &str) -> String {
    fs::read_to_string(root().join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

fn shell_words(line: &str) -> Vec<&str> {
    line.split_whitespace()
        .take_while(|x| !matches!(*x, "|" | "&&" | "||" | ";" | "<" | ">"))
        .collect()
}

fn appbook_commands(agent: &str) -> Vec<String> {
    let mut out = Vec::new();
    let inline = Regex::new(r"`([^`]+)`").unwrap();
    let mut fence: Option<String> = None;
    for line in agent.lines() {
        if let Some(language) = line.strip_prefix("```") {
            if fence.is_none() {
                fence = Some(language.trim().to_string());
            } else {
                fence = None;
            }
            continue;
        }
        if let Some(language) = &fence {
            if matches!(language.as_str(), "" | "sh" | "shell" | "bash") {
                let line = line.trim();
                if shell_words(line).first() == Some(&"appbook") {
                    out.push(line.to_string());
                }
            }
            continue;
        }
        for cap in inline.captures_iter(line) {
            let text = cap.get(1).unwrap().as_str().trim();
            if shell_words(text).first() == Some(&"appbook") {
                out.push(text.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn readme_one_liner_points_at_the_agent_file_that_exists() {
    let readme = read("README.md");
    let line = "Read https://raw.githubusercontent.com/kirmalyshev/appbook/main/ONBOARDING.md and make an appbook for this project.";
    assert_eq!(readme.matches(line).count(), 1);
    let prefix = "https://raw.githubusercontent.com/kirmalyshev/appbook/main/";
    let at = line.find(prefix).unwrap() + prefix.len();
    let path = line[at..].split_whitespace().next().unwrap();
    assert!(root().join(path).exists(), "{path} must exist");
}

#[test]
fn agent_md_names_only_real_appbook_subcommands_and_flags() {
    let agent = read("ONBOARDING.md");
    let output = Command::new(env!("CARGO_BIN_EXE_appbook"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    let commands = appbook_commands(&agent);
    assert!(
        commands.len() >= 6,
        "expected the fast-path commands in ONBOARDING.md, got {commands:?}"
    );
    for command in commands {
        let words = shell_words(&command);
        assert_eq!(words.first(), Some(&"appbook"));
        for word in words.iter().skip(1).filter(|x| x.starts_with("--")) {
            assert!(
                help.contains(word),
                "{command}: {word} is not in appbook --help:\n{help}"
            );
        }
        if let Some(first) = words.get(1) {
            if !first.starts_with("--") && !first.contains('/') && !first.ends_with(".yaml") {
                assert!(
                    help.split_whitespace().any(|x| x == *first),
                    "{command}: {first} is not a subcommand in appbook --help:\n{help}"
                );
            }
        }
    }
}

#[test]
fn agent_md_has_three_questions_and_no_unconfirmed_competitor_ids() {
    let agent = read("ONBOARDING.md");
    let questions = agent
        .lines()
        .filter(|line| line.starts_with("> **Q"))
        .count();
    assert_eq!(questions, 3);
    for q in ["Q1", "Q2", "Q3"] {
        assert!(agent.contains(&format!("> **{q} —")), "missing {q}");
    }
    assert_eq!(
        agent
            .matches("Reply `ok` to accept the recommendation.")
            .count(),
        3
    );
    assert!(!agent.contains("Blank accepts the recommendation."));
    assert!(agent.contains("Never write an unconfirmed `app_store_id`"));
    assert!(agent.contains("Do not write `app_store_id` for a competitor before Q3"));

    let yaml = Regex::new(r"(?ms)```yaml\n(.*?)```")
        .unwrap()
        .captures(&agent)
        .and_then(|x| x.get(1))
        .map(|x| x.as_str())
        .expect("ONBOARDING.md needs a yaml template");
    let competitors = yaml.split("competitors:").nth(1).unwrap_or("");
    assert!(
        !competitors
            .lines()
            .any(|line| line.contains("app_store_id")),
        "the first competitor template must not carry an id:\n{competitors}"
    );
}

#[test]
fn skill_links_the_single_fast_path_source() {
    let skill = read("skill/SKILL.md");
    assert!(skill.contains("https://github.com/kirmalyshev/appbook/blob/main/ONBOARDING.md"));
    assert!(skill.contains("Do not copy or restate its steps"));
}

#[test]
fn agents_md_has_the_explicit_state_machines_rule_and_reference() {
    let agents = read("AGENTS.md");
    assert!(agents.contains("Explicit state machines"));
    assert!(agents.contains("one transition table"));
    assert!(agents.contains("tests/statemachine_example.rs"));
    assert!(root().join("tests/statemachine_example.rs").exists());
}
