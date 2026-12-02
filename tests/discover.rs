use appbook::books::compare_book;
use appbook::detect::{HttpGet, HttpResponse};
use appbook::discover::{discover, format_candidate, keywords};
use appbook::spec::Spec;
use std::cell::RefCell;
use std::fs;

fn yaml(x: &str) -> Spec {
    serde_norway::from_str(x).unwrap()
}

struct Mock<F: Fn(&str) -> HttpResponse>(F);
impl<F: Fn(&str) -> HttpResponse> HttpGet for Mock<F> {
    fn get(&self, url: &str) -> Result<HttpResponse, String> {
        Ok((self.0)(url))
    }
}

fn response(body: serde_json::Value) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: serde_json::to_vec(&body).unwrap(),
    }
}

fn hit(id: u64, title: &str, seller: &str, ratings: u64) -> serde_json::Value {
    serde_json::json!({
        "trackId": id,
        "trackName": title,
        "sellerName": seller,
        "userRatingCount": ratings,
    })
}

#[test]
fn discover_ranks_dedupes_and_includes_mac_and_charts() {
    let dir = tempfile::tempdir().unwrap();
    let spec = yaml(
        "app:\n  name: Own App\n  pitch: Focus timing for people who work\n  keywords: [focus timer, habit tracker]\n  app_store_id: '999999'\nmarket:\n  category: Productivity\n  countries: [US, DE]\n",
    );
    let requested = RefCell::new(Vec::<String>::new());
    let http = Mock(|url| {
        requested.borrow_mut().push(url.to_string());
        if url.contains("rss.applemarketingtools.com") {
            return response(serde_json::json!({
                "feed": {"results": [
                    {"id":"555555","name":"Chart Focus","artistName":"Chart Co","genres":[{"name":"Productivity"}]},
                    {"id":"666666","name":"Game Chart","artistName":"Game Co","genres":[{"name":"Games"}]}
                ]}
            }));
        }
        let mut results = Vec::new();
        if url.contains("entity=software") {
            if url.contains("term=focus%20timer") {
                results.push(hit(111111, "Focus One", "Focus Co", 250));
                if url.contains("country=us") {
                    results.push(hit(222222, "Focus Two", "Focus Co", 500));
                    results.push(hit(999999, "Own App", "Own Co", 999));
                }
            }
            if url.contains("term=habit%20tracker") && url.contains("country=us") {
                results.push(hit(111111, "Focus One", "Focus Co", 250));
            }
            if url.contains("term=habit%20tracker") && url.contains("country=de") {
                results.push(hit(333333, "Habit Drei", "Habit Co", 200));
            }
        }
        if url.contains("entity=macSoftware") && url.contains("term=focus%20timer") {
            results.push(hit(444444, "Mac Focus", "Mac Co", 100));
            results.push(hit(111111, "Focus One", "Focus Co", 250));
        }
        response(serde_json::json!({"results": results}))
    });

    let (candidates, failed) = discover(&spec, dir.path(), &http);
    assert_eq!(failed, Vec::<String>::new());
    let urls = requested.borrow();
    assert_eq!(urls.len(), 12);
    assert!(urls.iter().any(|u| u.contains("entity=software")));
    assert!(urls.iter().any(|u| u.contains("entity=macSoftware")));
    assert!(urls.iter().any(|u| u.contains("country=de")));
    assert!(urls.iter().any(|u| u.contains("top-free")));
    assert!(urls.iter().any(|u| u.contains("top-paid")));

    assert_eq!(candidates[0].id, "111111");
    assert_eq!(candidates[0].hits, 3);
    assert_eq!(candidates[0].total, 4);
    assert_eq!(candidates[0].countries, vec!["DE", "US"]);
    assert!(candidates
        .iter()
        .any(|x| x.id == "444444" && x.title == "Mac Focus"));
    assert!(candidates.iter().any(|x| x.id == "555555" && x.hits == 0));
    assert!(!candidates.iter().any(|x| x.id == "666666"));
    assert!(!candidates.iter().any(|x| x.id == "999999"));
    let ids: std::collections::HashSet<_> = candidates.iter().map(|x| x.id.as_str()).collect();
    assert_eq!(ids.len(), candidates.len(), "candidates are de-duplicated");
    assert_eq!(
        format_candidate(&candidates[0]),
        "candidate 111111 Focus One by Focus Co — hits 3/4, countries DE, US, ratings 250"
    );
}

#[test]
fn keywords_are_explicit_or_derived_from_name_and_pitch() {
    let explicit = yaml("app:\n  name: X\n  keywords: [focus timer, habit tracker]\n");
    assert_eq!(keywords(&explicit), vec!["focus timer", "habit tracker"]);
    let derived = yaml("app:\n  name: MealMark\n  pitch: Simple time tracking for freelancers\n");
    let got = keywords(&derived);
    assert!(got.contains(&"time tracking".to_string()), "got {got:?}");
    let name_only = yaml("app:\n  name: MealMark\n");
    assert_eq!(keywords(&name_only), vec!["meal mark"]);
    let macos = yaml("app:\n  name: X\n  pitch: macOS companion for StudioKit Classic\n");
    assert!(keywords(&macos).contains(&"macos companion".to_string()));
    let blended = yaml("app:\n  name: MealMark\n  pitch: photo\n");
    assert_eq!(keywords(&blended)[0], "photo");
    assert!(keywords(&blended).contains(&"meal mark".to_string()));
}

fn meta_json(id: &str, name: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "id": id,
        "name": name,
        "screenshots": ["01.jpg"]
    }))
    .unwrap()
}

#[test]
fn compare_warns_until_three_competitors_have_store_or_landing_data() {
    let dir = tempfile::tempdir().unwrap();
    let spec = yaml(
        "market:\n  countries: [US]\ncompetitors:\n  - name: One\n  - name: Two\n  - name: Three\n    captures:\n      landing: ref/three\n",
    );
    let compare = compare_book(&spec, dir.path());
    assert!(compare.contains("thin set: 0 competitors with data; run appbook discover"));

    let one = dir.path().join("store/one/us");
    fs::create_dir_all(&one).unwrap();
    fs::write(one.join("meta.json"), meta_json("111111", "One")).unwrap();
    let compare = compare_book(&spec, dir.path());
    assert!(compare.contains("thin set: 1 competitors with data; run appbook discover"));

    let two = dir.path().join("book/shots/reference/two/en");
    fs::create_dir_all(&two).unwrap();
    fs::write(two.join("home-390.jpg"), "jpeg").unwrap();
    let compare = compare_book(&spec, dir.path());
    assert!(compare.contains("thin set: 2 competitors with data; run appbook discover"));

    let three = dir.path().join("ref/three");
    fs::create_dir_all(&three).unwrap();
    fs::write(three.join("home.jpg"), "jpeg").unwrap();
    let compare = compare_book(&spec, dir.path());
    assert!(!compare.contains("thin set:"));
}
