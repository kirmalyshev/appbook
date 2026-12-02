pub mod books;
pub mod detect;
pub mod discover;
pub mod interview;
pub mod project;
pub mod quick;
pub mod run;
pub mod skill;
pub mod spec;
pub mod store;
pub mod thumbs;

pub fn prompt(question: &str) -> Option<String> {
    use std::io::Write;
    print!("{question}: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        Err(_) => None,
    }
}
