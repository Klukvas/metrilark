//! Stage-one heuristics specified by privacy.md; numeric values stay untouched.
use regex::Regex;
use serde_json::{Map, Value};
use std::net::IpAddr;

/// Version of the stage-one rules of privacy.md, stored with every event.
pub const CLEANER_VERSION: u16 = 2;

static PATTERNS: std::sync::LazyLock<Vec<(&'static str, Result<Regex, regex::Error>)>> =
    std::sync::LazyLock::new(|| {
        [
            r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*",
            r"[^\s@]+@[^\s@]+\.[^\s@]{2,}",
            r"\A[+0-9 ()\.\-]+\z",
            r"\A[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\z",
            r"\A[0-9a-fA-F]{32,}\z",
            r"\A[A-Za-z0-9+/_=\-]{32,}\z",
            r"\A[A-Z]{2}[0-9]{2}[A-Z0-9]{11,30}\z",
        ]
        .into_iter()
        .map(|pattern| (pattern, Regex::new(pattern)))
        .collect()
    });
fn matches(pattern: &str, value: &str) -> bool {
    PATTERNS
        .iter()
        .find(|(source, _)| *source == pattern)
        .is_some_and(|(_, regex)| regex.as_ref().is_ok_and(|regex| regex.is_match(value)))
}
pub fn is_jwt(value: &str) -> bool {
    matches(
        r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*",
        value,
    )
}
pub fn is_pii(value: &str) -> bool {
    redaction_rule(value).is_some()
}
pub(crate) fn redaction_rule(value: &str) -> Option<&'static str> {
    let checks = [
        ("email", matches(r"[^\s@]+@[^\s@]+\.[^\s@]{2,}", value)),
        ("jwt", is_jwt(value)),
        (
            "bearer",
            value
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("bearer ")),
        ),
        ("card", is_card(value)),
        ("iban", is_iban(value)),
        (
            "phone",
            matches(r"\A[+0-9 ()\.\-]+\z", value)
                && value.bytes().filter(u8::is_ascii_digit).count() >= 9,
        ),
        ("ip", value.parse::<IpAddr>().is_ok()),
        (
            "uuid",
            matches(
                r"\A[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\z",
                value,
            ),
        ),
        ("hex", matches(r"\A[0-9a-fA-F]{32,}\z", value)),
        (
            "secret",
            matches(r"\A[A-Za-z0-9+/_=\-]{32,}\z", value)
                && entropy(value) >= 3.0
                && !is_readable_slug(value),
        ),
    ];
    checks
        .into_iter()
        .find_map(|(rule, found)| found.then_some(rule))
}

/// First parts of common API-key shapes; such a value is never a slug.
const KEY_PREFIXES: [&str; 17] = [
    "sk", "pk", "rk", "mlk", "whsec", "ghp", "gho", "ghs", "ghu", "ghr", "glpat", "pat", "xapp",
    "xoxa", "xoxb", "xoxp", "xoxs",
];
/// `jane-doe-at-gmail-com`: an e-mail address written as a slug.
const MAIL_PROVIDERS: [&str; 10] = [
    "gmail",
    "yahoo",
    "outlook",
    "hotmail",
    "icloud",
    "proton",
    "protonmail",
    "yandex",
    "ukr",
    "mail",
];
const MAIL_DOMAINS: [&str; 6] = ["com", "net", "org", "ua", "ru", "me"];

fn is_slugged_email(parts: &[&str]) -> bool {
    parts.iter().enumerate().any(|(index, part)| {
        let mut rest = parts.iter().skip(index + 1);
        *part == "at"
            && rest.next().is_some_and(|p| MAIL_PROVIDERS.contains(p))
            && rest
                .find(|p| **p != "dot")
                .is_some_and(|p| MAIL_DOMAINS.contains(p))
    })
}

enum SlugPart {
    Number(usize),
    /// `is_word`: two letters or more with a vowel; `is_hex`: letters a–f only.
    Letters {
        is_word: bool,
        is_long: bool,
        is_hex: bool,
    },
    /// Short letter-digit mix such as `2fa` or `web3`, with its digit count.
    Tag(usize),
}

fn slug_part(part: &str) -> Option<SlugPart> {
    let bytes = part.as_bytes();
    let length = bytes.len();
    let is_vowel = |byte: &u8| b"aeiouy".contains(byte);
    if length == 0
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        None
    } else if bytes.iter().all(u8::is_ascii_digit) {
        Some(SlugPart::Number(length))
    } else if bytes.iter().all(u8::is_ascii_lowercase) {
        let consonant_run = bytes.split(is_vowel).map(<[u8]>::len).max().unwrap_or(0);
        let is_word = length >= 2 && bytes.iter().any(is_vowel);
        (length <= 24 && consonant_run <= 5).then(|| SlugPart::Letters {
            is_word,
            is_long: is_word && length >= 5,
            is_hex: bytes.iter().all(u8::is_ascii_hexdigit),
        })
    } else {
        let digits = bytes.iter().filter(|b| b.is_ascii_digit()).count();
        (length <= 4).then_some(SlugPart::Tag(digits))
    }
}

/// privacy.md, «Читаемый slug»: exempt from the «Секрет» heuristic only.
fn is_readable_slug(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() < 3 || parts.iter().any(|p| KEY_PREFIXES.contains(p)) || is_slugged_email(&parts)
    {
        return false;
    }
    let (mut words, mut long_words, mut unhexed, mut tags, mut digits) = (0, 0, 0, 0, 0);
    for part in &parts {
        match slug_part(part) {
            None => return false,
            Some(SlugPart::Number(length)) => digits += length,
            Some(SlugPart::Letters {
                is_word,
                is_long,
                is_hex,
            }) => {
                words += usize::from(is_word);
                long_words += usize::from(is_long);
                unhexed += usize::from(is_word && !is_hex);
            }
            Some(SlugPart::Tag(tag_digits)) => {
                tags += 1;
                digits += tag_digits;
            }
        }
    }
    digits <= 8 && tags <= 2 && unhexed >= 2 && long_words >= 2 && words * 2 >= parts.len()
}

fn entropy(value: &str) -> f64 {
    let counts = value.bytes().fold([0usize; 256], |mut counts, byte| {
        counts[usize::from(byte)] += 1;
        counts
    });
    counts
        .into_iter()
        .filter(|count| *count > 0)
        .map(|count| {
            let probability = count as f64 / value.len() as f64;
            -probability * probability.log2()
        })
        .sum()
}
fn is_card(value: &str) -> bool {
    static CARD: std::sync::LazyLock<Result<Regex, regex::Error>> =
        std::sync::LazyLock::new(|| Regex::new(r"[0-9](?:[ -]?[0-9])*"));
    let Ok(regex) = CARD.as_ref() else {
        return false;
    };
    regex.find_iter(value).any(|run| {
        let groups: Vec<_> = run.as_str().split([' ', '-']).collect();
        (0..groups.len()).any(|start| {
            let mut digits = String::new();
            for group in &groups[start..] {
                if digits.len() + group.len() > 19 {
                    break;
                }
                digits.push_str(group);
                if digits.len() >= 13 && luhn(&digits) {
                    return true;
                }
            }
            false
        })
    })
}
fn luhn(value: &str) -> bool {
    value
        .bytes()
        .rev()
        .enumerate()
        .map(|(index, byte)| {
            let number = u32::from(byte - b'0') * if index % 2 == 0 { 1 } else { 2 };
            if number > 9 { number - 9 } else { number }
        })
        .sum::<u32>()
        .is_multiple_of(10)
}
fn is_iban(value: &str) -> bool {
    let compact = value.replace(' ', "");
    if !matches(r"\A[A-Z]{2}[0-9]{2}[A-Z0-9]{11,30}\z", &compact) {
        return false;
    }
    compact[4..]
        .bytes()
        .chain(compact[..4].bytes())
        .fold(0u32, |remainder, byte| {
            if byte.is_ascii_digit() {
                (remainder * 10 + u32::from(byte - b'0')) % 97
            } else {
                (remainder * 100 + u32::from(byte - b'A' + 10)) % 97
            }
        })
        == 1
}
fn contains(list: &str, token: &str) -> bool {
    list.split_whitespace().any(|item| item == token)
}
pub fn forbidden_key(key: &str) -> bool {
    let tokens: Vec<_> = key.split('_').filter(|token| !token.is_empty()).collect();
    contains("name key auth authorization cookie session login address mobile pass", key)
        || "email passw passphrase passcode apikey accesskey secretkey privatekey accesstoken refreshtoken authtoken firstname lastname fullname surname username userid phonenumber creditcard cardnumber nickname".split_whitespace().any(|part| key.contains(part))
        || tokens.iter().any(|token| contains("mail phone tel msisdn pwd secret token ssn iban cvv cvc passport dob birth birthday birthdate uid ip", token))
        || tokens.windows(2).any(|pair| forbidden_pair(pair[0], pair[1]))
}
fn forbidden_pair(first: &str, second: &str) -> bool {
    let pair = format!("{first} {second}");
    "api key,access key,secret key,private key,auth token,access token,refresh token,id token,session id,session token,session key,card number,cc number,credit card,phone number,mobile number,mobile phone,ip address,cookie id,cookie value,auth header,login name,login id,address line,address line1,address line2".split(',').any(|item| item == pair)
        || (second == "name" && contains("first last full given family middle display nick user customer client contact person owner buyer recipient sender holder account member real", first))
        || (second == "id" && contains("user customer client account member person contact device visitor subscriber buyer patient employee profile player student", first))
        || (second == "address" && contains("street home billing shipping postal mailing delivery residential email", first))
}
pub fn clean_properties(properties: &Map<String, Value>) -> Map<String, Value> {
    properties
        .iter()
        .filter(|(key, _)| !forbidden_key(key))
        .map(|(key, value)| {
            (
                key.clone(),
                if value.as_str().is_some_and(is_pii) {
                    Value::String("[redacted]".into())
                } else {
                    value.clone()
                },
            )
        })
        .collect()
}
