//! A small built-in price table for Claude models, used to fill
//! [`Usage::cost_usd`]. Prices are US dollars per million tokens, first-party API
//! rates, standard speed, 5-minute cache writes.

use stewpot_protocol::Usage;

/// Prices for one model, in US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    /// Uncached input.
    pub input: f64,
    /// Output.
    pub output: f64,
    /// Input written to cache (5-minute TTL).
    pub cache_write: f64,
    /// Input read from cache.
    pub cache_read: f64,
}

impl Price {
    /// A price whose cache rates follow the usual 1.25x write and 0.1x read.
    const fn standard(input: f64, output: f64) -> Price {
        Price { input, output, cache_write: input * 1.25, cache_read: input * 0.1 }
    }

    /// Cost of `usage` at this price.
    pub fn cost(&self, u: &Usage) -> f64 {
        (u.input_tokens as f64 * self.input
            + u.output_tokens as f64 * self.output
            + u.cache_write_tokens as f64 * self.cache_write
            + u.cache_read_tokens as f64 * self.cache_read)
            / 1_000_000.0
    }
}

/// Model-name prefixes and prices. The longest matching prefix wins.
const TABLE: &[(&str, Price)] = &[
    ("claude-fable-5-2", Price { input: 8.0, output: 40.0, cache_write: 10.0, cache_read: 0.20 }),
    ("claude-fable-5-1", Price { input: 10.0, output: 50.0, cache_write: 12.5, cache_read: 0.25 }),
    ("claude-fable-5", Price::standard(10.0, 50.0)),
    ("claude-opus-5-5", Price { input: 4.0, output: 20.0, cache_write: 5.0, cache_read: 0.20 }),
    ("claude-opus-5", Price::standard(5.0, 25.0)),
    ("claude-sonnet-5-5", Price { input: 2.0, output: 10.0, cache_write: 2.5, cache_read: 0.10 }),
    ("claude-sonnet-5", Price::standard(2.0, 10.0)),
    ("claude-haiku-5", Price::standard(0.10, 0.50)),
    ("claude-opus-4-8", Price::standard(5.0, 25.0)),
    ("claude-opus-4-7", Price::standard(5.0, 25.0)),
    ("claude-opus-4-6", Price::standard(5.0, 25.0)),
    ("claude-opus-4-5", Price::standard(5.0, 25.0)),
    ("claude-opus-4", Price::standard(15.0, 75.0)),
    ("claude-sonnet-4", Price::standard(3.0, 15.0)),
    ("claude-haiku-4", Price::standard(1.0, 5.0)),
];

/// The price for an Anthropic model, or `None` when unknown.
pub fn anthropic_price(model: &str) -> Option<Price> {
    TABLE
        .iter()
        .filter(|(prefix, _)| model.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, p)| *p)
}

/// Cost of `usage` on `model`, or `None` when the price is unknown.
pub fn anthropic_cost(model: &str, usage: &Usage) -> Option<f64> {
    anthropic_price(model).map(|p| p.cost(usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        assert_eq!(anthropic_price("claude-opus-5-5").unwrap().input, 4.0);
        assert_eq!(anthropic_price("claude-opus-5").unwrap().input, 5.0);
        assert_eq!(anthropic_price("claude-opus-4-1-20250805").unwrap().input, 15.0);
        assert_eq!(anthropic_price("claude-opus-4-6").unwrap().input, 5.0);
        assert_eq!(anthropic_price("claude-sonnet-4-5").unwrap().output, 15.0);
        assert_eq!(anthropic_price("claude-haiku-5-5").unwrap().input, 0.10);
        assert!(anthropic_price("gpt-4o").is_none());
        assert!(anthropic_price("claude-3-opus").is_none());
    }

    #[test]
    fn cost() {
        let u = Usage { input_tokens: 1_000_000, output_tokens: 100_000, cache_read_tokens: 1_000_000, cache_write_tokens: 0, cost_usd: None };
        let c = anthropic_cost("claude-opus-5-5", &u).unwrap();
        assert!((c - (4.0 + 2.0 + 0.2)).abs() < 1e-9);
    }
}
