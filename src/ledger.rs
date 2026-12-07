//! Whole microdollars for budgets and legacy quotes, with picodollar remainders for priced usage.
pub type Money = u128;
pub const DOLLAR: Money = 1_000_000;

pub const PICOS_PER_MICRO: u32 = 1_000_000;

/// Add two normalized fixed-point amounts without scaling the legacy u128 whole part.
pub fn add_cost(whole: u128, rem: u32, other: u128, fraction: u32) -> Option<(u128, u32)> {
    let sum = rem + fraction;
    Some((
        whole
            .checked_add(other)?
            .checked_add(u128::from(sum / PICOS_PER_MICRO))?,
        sum % PICOS_PER_MICRO,
    ))
}
pub(crate) fn is_zero(v: &u32) -> bool {
    *v == 0
}
pub fn exact_dollars(whole: u128, rem: u32) -> String {
    let mut s = dollars(whole);
    if rem != 0 {
        s.push_str(format!("{rem:06}").trim_end_matches('0'));
    }
    s
}
pub fn dollars(amount: Money) -> String {
    format!("${}.{:06}", amount / DOLLAR, amount % DOLLAR)
}

pub fn parse_dollars(raw: &str) -> Option<Money> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || !whole.bytes().all(|c| c.is_ascii_digit())
        || fraction.len() > 6
        || !fraction.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let fractional_digits = fraction
        .bytes()
        .fold(0u128, |n, digit| n * 10 + Money::from(digit - b'0'));
    whole
        .parse::<Money>()
        .ok()?
        .checked_mul(DOLLAR)?
        .checked_add(fractional_digits * 10u128.pow(6 - fraction.len() as u32))
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug)]
pub struct Quote {
    /// Input tokens at admission. Strict mode requires an exact billable count.
    pub input: u32,
    /// Strict dispatchers must enforce this output limit.
    pub max_output: u32,
    pub input_rate: u32,
    pub output_rate: u32,
}

impl Quote {
    pub fn cost(self, output: u32) -> Money {
        Money::from(self.input) * Money::from(self.input_rate)
            + Money::from(output) * Money::from(self.output_rate)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Usage {
    pub input: u128,
    pub output: u128,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(crate) struct Ledger {
    pub spent: Money,
    #[serde(default)]
    pub submicro_picos: u32,
    pub reserved: Money,
}
