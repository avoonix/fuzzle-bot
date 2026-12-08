use std::io::Write;

use flate2::{Compression, write::GzEncoder};

use crate::*;

fn gz(text: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(vec![], Compression::default());
    encoder.write_all(text.as_bytes()).expect("gzip");
    encoder.finish().expect("gzip")
}

const TAGS_CSV: &str = "id,name,category,post_count,created_at,updated_at,is_locked
1,fox,5,5000,2020-01-01,2020-01-01,f
2,canine,5,9000,2020-01-01,2020-01-01,f
3,mammal,5,90000,2020-01-01,2020-01-01,f
4,some_character,4,500,2020-01-01,2020-01-01,f
5,famous_character,4,2000,2020-01-01,2020-01-01,f
6,an_artist,1,9000,2020-01-01,2020-01-01,f
7,hi_res,7,9000,2020-01-01,2020-01-01,f
8,sticker,0,9000,2020-01-01,2020-01-01,f
9,rare,0,10,2020-01-01,2020-01-01,f
10,canid,5,8000,2020-01-01,2020-01-01,f
";

const ALIASES_CSV: &str = "id,antecedent_name,consequent_name,created_at,status,forum_post_id,forum_topic_id,reason,updated_at,creator_id,approver_id,post_count,down_votes,meh_votes,up_votes
1,vulpine,fox,2020-01-01,active,,,,2020-01-01,1,2,0,0,0,0
2,doggo,canine,2020-01-01,deleted,,,,2020-01-01,1,2,0,0,0,0
3,rare_alias,rare,2020-01-01,active,,,,2020-01-01,1,2,0,0,0,0
";

const IMPLICATIONS_CSV: &str = "id,antecedent_name,consequent_name,created_at,status,forum_post_id,forum_topic_id,reason,updated_at,approver_id,creator_id,descendant_names,down_votes,meh_votes,up_votes
1,fox,canine,2020-01-01,active,,,,2020-01-01,2,1,\"{canid,mammal}\",0,0,0
2,canine,hi_res,2020-01-01,active,,,,2020-01-01,2,1,{},0,0,0
3,canid,mammal,2020-01-01,pending,,,,2020-01-01,2,1,{},0,0,0
";

fn parsed() -> Tags {
    filter(
        parse_csv_gz(&gz(TAGS_CSV)).expect("valid CSV"),
        parse_csv_gz(&gz(ALIASES_CSV)).expect("valid CSV"),
        parse_csv_gz(&gz(IMPLICATIONS_CSV)).expect("valid CSV"),
        &Cutoff {
            min_post_count: 300,
            min_post_count_character: 1000,
        },
    )
}

#[test]
fn filter_keeps_the_import_rules() {
    let tags = parsed();
    let names: Vec<&str> = tags.tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["fox", "canine", "mammal", "famous_character", "canid"]);
    assert_eq!(tags.aliases, [("vulpine".to_owned(), "fox".to_owned())]);
    let edges: Vec<(&str, &str)> = tags
        .implications
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(edges, [("fox", "canid"), ("fox", "canine"), ("fox", "mammal")]);
}

#[test]
fn broken_csv_is_an_error() {
    let full = gz(TAGS_CSV);
    for cut in [10, full.len() / 2, full.len() - 1] {
        assert!(parse_csv_gz::<TagRow>(&full[..cut]).is_err(), "cut at {cut}");
    }
    parse_csv_gz::<TagRow>(&gz("id,name\n1,fox\n")).expect_err("invalid CSV");
}
