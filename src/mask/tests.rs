//! Every secret here is made up, and put together at build time so that no scanner takes this
//! file for a leak.

use super::*;

/// Each listed form and the part of it that must not be kept.
fn secrets() -> Vec<(&'static str, &'static str)> {
    vec![
        (concat!("sk", "-proj-abcd1234efgh"), "abcd1234"),
        (concat!("gh", "p_abcd1234efgh5678"), "abcd1234"),
        (concat!("github", "_pat_11abcd_efgh5678"), "efgh5678"),
        (concat!("xo", "xb-1111-2222-abcdef"), "2222-abcdef"),
        (concat!("AK", "IAABCDEFGH12345678"), "ABCDEFGH"),
        (concat!("eyJhbGci", ".eyJzdWIi.c2lnbmF0"), "c2lnbmF0"),
        (
            concat!("Authorization: Bear", "er abc123def456"),
            "abc123def",
        ),
        (concat!("Authorization: Basic ", "dXNlcjpwdw"), "dXNlcjpw"),
        (concat!("bear", "er abc123def456"), "abc123def"),
        ("password=hunter2", "hunter2"),
        ("PASSWORD: \"two words here\"", "words"),
        ("\"api_key\": \"k-short\"", "k-short"),
        ("export DB_TOKEN=abc", "abc"),
        ("client_secret = p)q]r!", "r!"),
        ("key: hunter2", "hunter2"),
        ("--password hunter2", "hunter2"),
        ("пароль: хантер2", "хантер2"),
        ("postgres://app:hunter2@db.example/x", "hunter2"),
        (concat!("aB3dE6gH9j", "K2mN5pQ8sT1v"), "K2mN5pQ8"),
    ]
}

#[test]
fn every_listed_form_is_masked_alone_in_a_sentence_and_over_two_lines() {
    for (secret, hidden) in secrets() {
        for text in [
            secret.to_string(),
            format!("Please use {secret} for the staging box, then tell me."),
            format!("The first line.\n{secret}\nThe last line."),
            format!("I ran it with ({secret}) and it worked"),
        ] {
            let masked = mask(&text);
            assert!(!masked.contains(hidden), "{text:?} -> {masked:?}");
            assert!(masked.contains(MASK), "{masked:?}");
            assert_eq!(mask(&masked), masked, "masking twice changes it");
        }
    }
}

#[test]
fn a_value_or_a_token_cut_by_a_line_break_is_masked_on_both_lines() {
    for text in [
        "password:\n  hunter2".to_string(),
        "the token:\n> abc123".to_string(),
        format!("{}\\\nqrst5678uvwx", concat!("gh", "p_abcd1234efgh")),
        format!("{}\nqrSt5678uvwx done", concat!("sk", "-abcd1234efgh")),
    ] {
        let masked = mask(&text);
        for hidden in ["hunter2", "abc123", "5678", "abcd1234"] {
            assert!(!masked.contains(hidden), "{text:?} -> {masked:?}");
        }
    }
}

#[test]
fn a_reply_that_quotes_a_file_keeps_none_of_its_secrets() {
    let reply = concat!(
        "Here is the file:\n```\n",
        "     1\tDB_PASSWORD=hunter2\n",
        "     2\tDATABASE_URL=postgres://app:s3cretpw@db.example/x\n",
        "> -----BEGIN OPENSSH PRIVATE ",
        "KEY-----\n> b3BlbnNzaC1rZXktdjEAAAAA\n> QyNTUxOQAAACD\n> -----END OPENSSH PRIVATE ",
        "KEY-----\n```\nThe rest stands."
    );
    let masked = mask(reply);
    for hidden in ["hunter2", "s3cretpw", "b3Blbn", "QyNTUx"] {
        assert!(!masked.contains(hidden), "{masked}");
    }
    assert!(masked.ends_with("```\nThe rest stands."), "{masked}");
    assert!(masked.contains("DB_PASSWORD=[masked]"), "{masked}");
    // A key whose last line is missing goes to the end.
    let cut = concat!("x\n-----BEGIN PRIVATE ", "KEY-----\nMIIEvQIBADAN\nmore");
    assert_eq!(mask(cut), "x\n[masked]");
}

#[test]
fn a_masked_text_never_says_how_long_the_secret_was() {
    assert_eq!(mask("password=ab"), mask("password=abcdefghijklmnop"));
    assert_eq!(mask("password=ab"), "password=[masked]");
}

#[test]
fn what_is_no_secret_stands() {
    for text in [
        "Merge it at 21002c87f3e37cf51dfb3895ead3d694693e1835 when green.",
        "Card 01MAV12MK3SD61DV3WVWH48W85 is answered: yes, always.",
        "The task-force risk-assessment is in docs/PROTOCOL.md, line 12.",
        "See https://github.com/o/r/pull/7 and tell agent:h/s/fleet-lead.",
        "I changed the password rules and added a token count.",
        "Два вопроса: что решили и когда?",
        "-----BEGIN CERTIFICATE-----",
    ] {
        assert_eq!(mask(text), text);
    }
}
