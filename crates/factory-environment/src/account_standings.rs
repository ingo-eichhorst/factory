//! What an observer says of the AI accounts, made safe to show (#470).
//!
//! An account belongs to a person, and its provider knows it by an address or
//! a number. Neither may reach the interface, the API or the log, whatever an
//! observer sends. So nothing of its text goes on as it came: its reference
//! becomes a digest of it, a plan and a provider stay only as short words, and
//! a reason loses what could name an account.
use factory_kernel::session_observation::AccountStanding;
use factory_kernel::Observed;
use sha2::{Digest, Sha256};

/// More digits than a plan's name has, and fewer than an account's number.
const A_NUMBER: usize = 6;

pub(crate) fn safe(mut told: Observed<Vec<AccountStanding>>) -> Observed<Vec<AccountStanding>> {
    for account in told.value.iter_mut().flatten() {
        account.account = reference(&account.account);
        account.provider = account.provider.take().and_then(|text| word(&text));
        account.plan_type = account.plan_type.take().and_then(|text| word(&text));
    }
    told.unknown = told.unknown.map(|reason| without_names(&reason));
    told
}

const PREFIX: &str = "account-";
pub const REFERENCE_DIGITS: usize = 12;

/// The reference Factory knows an account by: the same one every time the
/// observer sends the same text. Nothing can be read from it, though somebody
/// who knows the text already can recognise it.
pub fn reference(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{PREFIX}{}", &hex[..REFERENCE_DIGITS])
}

/// Whether `text` has the form of one.
pub fn is_reference(text: &str) -> bool {
    let hex = |c: char| matches!(c, '0'..='9' | 'a'..='f');
    text.strip_prefix(PREFIX)
        .is_some_and(|digits| digits.len() == REFERENCE_DIGITS && digits.chars().all(hex))
}

/// A name such as `anthropic` or `Max 20x`, or nothing.
fn word(text: &str) -> Option<String> {
    let text = text.trim();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '+');
    ((1..=32).contains(&text.len()) && text.chars().all(plain) && !could_name_an_account(text))
        .then(|| text.to_string())
}

fn could_name_an_account(text: &str) -> bool {
    text.contains('@') || text.chars().filter(char::is_ascii_digit).count() >= A_NUMBER
}

/// A reason, with every word in it that could name an account left out.
/// An address is one word. A number may be written in groups and with a label
/// at its first, so neighbours that hold digits are one.
fn without_names(reason: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut group: Vec<&str> = Vec::new();
    let mut words = reason.split_whitespace().peekable();
    while let Some(word) = words.next() {
        group.push(word);
        let digits = |word: &str| word.chars().any(|c| c.is_ascii_digit());
        let figures = |word: &str| digits(word) || !word.chars().any(char::is_alphabetic);
        if figures(word) && words.peek().is_some_and(|next| figures(next)) {
            continue;
        }
        let text = std::mem::take(&mut group).join(" ");
        kept.push(if could_name_an_account(&text) {
            "…".into()
        } else {
            text
        });
    }
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(account: &str, provider: &str, plan_type: &str) -> AccountStanding {
        AccountStanding {
            account: account.into(),
            provider: Some(provider.into()),
            plan_type: Some(plan_type.into()),
            windows: Vec::new(),
            read_at: None,
        }
    }

    #[test]
    fn no_address_and_no_number_of_an_account_comes_through_in_any_field() {
        let names = [
            "ada@example.org",
            "4711081542",
            "0b9d7c1e-52aa-4c3f-9a77-1f0e8b6d2c34",
        ];
        // Written in groups it is one number still.
        let grouped = [
            "4711 0815 42",
            "47 11 / 08 15 42",
            "id=4711 0815",
            "no:47 1108a",
        ];
        for name in grouped {
            let reason = format!("no login for {name} within 5 seconds");
            assert_eq!(without_names(&reason), "no login for … within 5 seconds");
        }
        for name in names {
            let told = safe(Observed::known(
                "stub",
                vec![standing(name, name, &format!("team of {name}"))],
            ));
            let wire = serde_json::to_string(&told).unwrap();
            assert!(!wire.contains(name), "{wire}");
            let account = &told.value.unwrap()[0];
            assert_eq!((&account.provider, &account.plan_type), (&None, &None));
            let failed = safe(Observed::unknown(
                "stub",
                format!("no login for {name}, try again"),
            ));
            assert_eq!(failed.unknown.as_deref(), Some("no login for … try again"));
        }
    }

    #[test]
    fn a_reference_stays_the_same_and_tells_two_accounts_apart() {
        assert_eq!(reference("one"), reference("one"));
        assert_ne!(reference("one"), reference("two"));
        assert!(is_reference(&reference("one")));
        for other in [
            "one",
            "account-",
            "account-0123456789AB",
            "account-0123456789abc",
            "ada@example.org",
        ] {
            assert!(!is_reference(other), "{other}");
        }
    }

    #[test]
    fn the_names_of_providers_and_plans_stay() {
        let told = safe(Observed::known(
            "stub",
            vec![standing("x", "anthropic", " default_claude_max_20x ")],
        ));
        let account = &told.value.unwrap()[0];
        assert_eq!(account.provider.as_deref(), Some("anthropic"));
        assert_eq!(account.plan_type.as_deref(), Some("default_claude_max_20x"));
        for text in ["", "Max\n20x", &"x".repeat(33), "<b>pro</b>"] {
            assert_eq!(word(text), None, "{text}");
        }
    }
}
