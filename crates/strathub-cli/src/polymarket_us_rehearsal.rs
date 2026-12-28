//! Offline order lifecycle rehearsal for the selected Polymarket US retail API.

use crate::demo_checkpoint::write_new_json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::BufReader,
    path::Path,
};

const UNIT: u64 = 1_000_000; // microdollars per contract
const MAX_HELD_HUNDREDTHS: u16 = 100;
const MAX_FEE_MICROS_PER_ORDER: u64 = 50_000;

type RehearsalResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum Side {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct Fill {
    id: String,
    order_id: String,
    market_slug: String,
    side: Side,
    quantity_hundredths: u16,
    yes_price_cents: u8,
    fee_micros: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Active {
    signal_id: String,
    market_slug: String,
    side: Side,
    limit_cents: u8,
    remaining_hundredths: u16,
    order_id: Option<String>,
    fees_micros: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Checkpoint {
    cash_micros: u64,
    yes_hundredths: u16,
    resting_order_id: Option<String>,
    resting_hundredths: u16,
}

#[derive(Serialize, Deserialize)]
struct State {
    slug: String,
    tick_cents: u8,
    cash_micros: u64,
    yes_hundredths: u16,
    fees_micros: u64,
    active: Option<Active>,
    halted: bool,
    reconciled_since_halt: bool,
    settled: bool,
    seen: BTreeSet<String>,
    fills: BTreeMap<String, Fill>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Submit {
        signal_id: String,
        market_slug: String,
        side: Side,
        yes_limit_cents: u8,
        executable_yes_cents: u8,
        depth_hundredths: u16,
        quote_age_ms: u64,
    },
    Ack {
        signal_id: String,
        order_id: String,
        market_slug: String,
        side: Side,
    },
    Reject {
        signal_id: String,
    },
    Fill {
        fill: Fill,
    },
    Cancel {
        order_id: String,
    },
    Disconnect,
    Restart,
    Halt,
    Reconcile {
        checkpoint: Checkpoint,
    },
    Resume,
    Settle {
        market_slug: String,
        yes_won: bool,
    },
}

#[derive(Deserialize)]
struct Scenario {
    schema_version: u32,
    market_slug: String,
    yes_tick_cents: u8,
    starting_cash_micros: u64,
    events: Vec<Event>,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

impl State {
    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            cash_micros: self.cash_micros,
            yes_hundredths: self.yes_hundredths,
            resting_order_id: self
                .active
                .as_ref()
                .and_then(|order| order.order_id.clone()),
            resting_hundredths: self
                .active
                .as_ref()
                .map_or(0, |order| order.remaining_hundredths),
        }
    }

    fn halt(&mut self) {
        self.halted = true;
        self.reconciled_since_halt = false;
    }

    fn event(&mut self, event: Event) -> RehearsalResult<Option<Value>> {
        match event {
            Event::Submit {
                signal_id,
                market_slug,
                side,
                yes_limit_cents,
                executable_yes_cents,
                depth_hundredths,
                quote_age_ms,
            } => {
                if self.halted || self.settled || self.active.is_some() {
                    return Err(
                        "Polymarket US rehearsal is halted, settled, or has unresolved intent"
                            .into(),
                    );
                }
                if self.slug != market_slug
                    || !identifier(&signal_id)
                    || self.seen.contains(&signal_id)
                {
                    return Err("Invalid market or repeated signal".into());
                }
                let tick_ok =
                    |price: u8| price > 0 && price < 100 && price.is_multiple_of(self.tick_cents);
                let crosses_at_limit = match side {
                    Side::Bid => executable_yes_cents <= yes_limit_cents,
                    Side::Ask => executable_yes_cents >= yes_limit_cents,
                };
                let requested = match side {
                    Side::Bid => MAX_HELD_HUNDREDTHS,
                    Side::Ask => self.yes_hundredths,
                };
                if !tick_ok(yes_limit_cents)
                    || !tick_ok(executable_yes_cents)
                    || !crosses_at_limit
                    || depth_hundredths < requested
                    || quote_age_ms > 5_000
                {
                    return Err(
                        "Quote is stale, too shallow, or outside the YES limit or tick".into(),
                    );
                }
                match side {
                    Side::Bid
                        if self.yes_hundredths != 0
                            || self.cash_micros
                                < u64::from(yes_limit_cents) * 10_000
                                    + MAX_FEE_MICROS_PER_ORDER =>
                    {
                        return Err(
                            "Entry exceeds the conservative one-contract position or cash reserve"
                                .into(),
                        );
                    }
                    Side::Ask if requested == 0 || requested > MAX_HELD_HUNDREDTHS => {
                        return Err(
                            "Exit requires a reconciled YES position within the one-contract limit"
                                .into(),
                        );
                    }
                    _ => {}
                }
                self.seen.insert(signal_id.clone());
                self.active = Some(Active {
                    signal_id,
                    market_slug: market_slug.clone(),
                    side,
                    limit_cents: yes_limit_cents,
                    remaining_hundredths: requested,
                    order_id: None,
                    fees_micros: 0,
                });
                return Ok(Some(json!({
                    "marketSlug": market_slug,
                    "side": side,
                    "price": { "value": format!("0.{yes_limit_cents:02}"), "currency": "USD" },
                    "quantity": format!("{}.{:02}", requested / 100, requested % 100),
                    "time_in_force": "TIME_IN_FORCE_IMMEDIATE_OR_CANCEL",
                })));
            }
            Event::Ack {
                signal_id,
                order_id,
                market_slug,
                side,
            } => {
                let order = self
                    .active
                    .as_mut()
                    .ok_or("Acknowledgement without an intent")?;
                if order.signal_id != signal_id
                    || order.order_id.is_some()
                    || !identifier(&order_id)
                    || market_slug != order.market_slug
                    || side != order.side
                {
                    return Err(
                        "Acknowledgement disagrees with the pending instrument, side or identity"
                            .into(),
                    );
                }
                order.order_id = Some(order_id);
                self.reconciled_since_halt = false;
            }
            Event::Reject { signal_id } => {
                if !self
                    .active
                    .as_ref()
                    .is_some_and(|order| order.order_id.is_none() && order.signal_id == signal_id)
                {
                    return Err("Reject requires an unacknowledged intent".into());
                }
                self.active = None;
                self.reconciled_since_halt = false;
            }
            Event::Fill { fill } => self.apply_fill(fill)?,
            Event::Cancel { order_id } => {
                if self
                    .active
                    .as_ref()
                    .and_then(|order| order.order_id.as_deref())
                    != Some(order_id.as_str())
                {
                    return Err("Cancellation disagrees with active order identity".into());
                }
                self.active = None;
                self.reconciled_since_halt = false;
            }
            Event::Disconnect | Event::Halt => self.halt(),
            Event::Restart => {
                *self = serde_json::from_slice(&serde_json::to_vec(self)?)?;
                self.halt();
            }
            Event::Reconcile { checkpoint } => {
                if !self.halted
                    || self
                        .active
                        .as_ref()
                        .is_some_and(|order| order.order_id.is_none())
                    || self.checkpoint() != checkpoint
                {
                    return Err("Account snapshot differs or the order outcome is unknown".into());
                }
                self.reconciled_since_halt = true;
            }
            Event::Resume => {
                if !self.halted || !self.reconciled_since_halt || self.active.is_some() {
                    return Err(
                        "Resume requires a reconciled account and no remaining order".into(),
                    );
                }
                self.halted = false;
                self.reconciled_since_halt = false;
            }
            Event::Settle {
                market_slug,
                yes_won,
            } => {
                if market_slug != self.slug || self.settled || self.active.is_some() {
                    return Err("Settlement does not match a quiet, unresolved proposition".into());
                }
                let payout = if yes_won {
                    u64::from(self.yes_hundredths) * UNIT / 100
                } else {
                    0
                };
                self.cash_micros = self
                    .cash_micros
                    .checked_add(payout)
                    .ok_or("Cash overflow")?;
                self.yes_hundredths = 0;
                self.settled = true;
                self.halt();
            }
        }
        Ok(None)
    }

    fn apply_fill(&mut self, fill: Fill) -> RehearsalResult<()> {
        if let Some(prior) = self.fills.get(&fill.id) {
            return if prior == &fill {
                Ok(())
            } else {
                Err("Conflicting duplicate fill".into())
            };
        }
        let order = self.active.as_mut().ok_or("Fill without an active order")?;
        let within_limit = match order.side {
            Side::Bid => fill.yes_price_cents <= order.limit_cents,
            Side::Ask => fill.yes_price_cents >= order.limit_cents,
        };
        if !identifier(&fill.id)
            || order.order_id.as_deref() != Some(fill.order_id.as_str())
            || order.market_slug != fill.market_slug
            || order.side != fill.side
            || !within_limit
            || !(1..100).contains(&fill.yes_price_cents)
            || fill.quantity_hundredths == 0
            || fill.quantity_hundredths > order.remaining_hundredths
            || fill.fee_micros > MAX_FEE_MICROS_PER_ORDER.saturating_sub(order.fees_micros)
        {
            return Err(
                "Fill exceeds the reconciled order identity, YES limit, quantity or fees".into(),
            );
        }
        let notional = u64::from(fill.yes_price_cents) * u64::from(fill.quantity_hundredths) * 100;
        match order.side {
            Side::Bid => {
                self.cash_micros = self
                    .cash_micros
                    .checked_sub(notional + fill.fee_micros)
                    .ok_or("Fill exceeds cash")?;
                self.yes_hundredths += fill.quantity_hundredths;
            }
            Side::Ask => {
                self.cash_micros = self
                    .cash_micros
                    .checked_add(notional)
                    .and_then(|cash| cash.checked_sub(fill.fee_micros))
                    .ok_or("Invalid exit cash")?;
                self.yes_hundredths = self
                    .yes_hundredths
                    .checked_sub(fill.quantity_hundredths)
                    .ok_or("Fill exceeds held YES")?;
            }
        }
        self.fees_micros += fill.fee_micros;
        order.fees_micros += fill.fee_micros;
        order.remaining_hundredths -= fill.quantity_hundredths;
        if order.remaining_hundredths == 0 {
            self.active = None;
        }
        self.fills.insert(fill.id.clone(), fill);
        self.reconciled_since_halt = false;
        Ok(())
    }
}

fn rehearse(scenario: Scenario) -> RehearsalResult<Value> {
    if scenario.schema_version != 1
        || !identifier(&scenario.market_slug)
        || !(1..=10).contains(&scenario.yes_tick_cents)
        || scenario.events.len() > 10_000
    {
        return Err("Unsupported Polymarket US fixture parameters".into());
    }
    let mut state = State {
        slug: scenario.market_slug,
        tick_cents: scenario.yes_tick_cents,
        cash_micros: scenario.starting_cash_micros,
        yes_hundredths: 0,
        fees_micros: 0,
        active: None,
        halted: false,
        reconciled_since_halt: false,
        settled: false,
        seen: BTreeSet::new(),
        fills: BTreeMap::new(),
    };
    let mut requests = Vec::new();
    for (index, event) in scenario.events.into_iter().enumerate() {
        if let Some(body) = state
            .event(event)
            .map_err(|err| format!("fixture event {}: {err}", index + 1))?
        {
            requests.push(body);
        }
    }
    Ok(json!({
        "schema_version": 1, "venue": "polymarket_us_retail", "environment": "offline_fixture",
        "prepared_order_bodies": requests, "checkpoint": state.checkpoint(),
        "fills": state.fills.len(), "fees_micros": state.fees_micros, "halted": state.halted,
        "settled": state.settled, "venue_orders_sent": 0,
    }))
}

pub(crate) fn run(fixture: &Path, journal: &Path) -> RehearsalResult<String> {
    let scenario = serde_json::from_reader(BufReader::new(File::open(fixture)?))?;
    let report = rehearse(scenario)?;
    write_new_json(journal, &report)?;
    Ok(serde_json::to_string_pretty(&report)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/polymarket-us-rehearsal-v1.json");

    #[test]
    fn reconciles_a_partial_entry_exit_and_settlement_without_double_counting() {
        let report = rehearse(serde_json::from_str(FIXTURE).unwrap()).unwrap();
        assert_eq!(report["prepared_order_bodies"][0]["side"], "BID");
        assert_eq!(report["prepared_order_bodies"][2]["side"], "ASK");
        assert_eq!(report["prepared_order_bodies"][2]["quantity"], "0.40");
        assert_eq!(report["prepared_order_bodies"][2]["price"]["value"], "0.50");
        assert_eq!(report["fills"], 2);
        assert_eq!(report["fees_micros"], 5_000);
        assert_eq!(report["checkpoint"]["cash_micros"], 10_167_500);
        assert_eq!(report["checkpoint"]["yes_hundredths"], 0);
        assert_eq!(report["halted"], true);
        assert_eq!(report["venue_orders_sent"], 0);
    }

    #[test]
    fn rejects_stale_quotes_mismatched_accounts_and_wrong_fills() {
        for (index, field, replacement, reason) in [
            (0, "quote_age_ms", json!(5001), "Quote is stale"),
            (
                7,
                "checkpoint",
                json!({"cash_micros":1,"yes_hundredths":40,"resting_order_id":"buy-ack","resting_hundredths":60}),
                "Account snapshot differs",
            ),
            (3, "side", json!("ASK"), "Acknowledgement disagrees"),
            (8, "order_id", json!("other"), "Cancellation disagrees"),
            (12, "signal_id", json!("entry-1"), "repeated signal"),
        ] {
            let mut fixture: Value = serde_json::from_str(FIXTURE).unwrap();
            fixture["events"][index][field] = replacement;
            let error = rehearse(serde_json::from_value(fixture).unwrap()).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
        let mut fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        fixture["events"][5]["fill"]["fee_micros"] = json!(2);
        assert!(rehearse(serde_json::from_value(fixture).unwrap())
            .unwrap_err()
            .to_string()
            .contains("Conflicting duplicate fill"));
    }

    #[test]
    fn reconnect_cannot_clear_an_ambiguous_submit() {
        let mut fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let events = fixture["events"].as_array_mut().unwrap();
        events.truncate(1);
        events.push(json!({"type":"restart"}));
        events.push(json!({"type":"reconcile","checkpoint":{"cash_micros":10000000,"yes_hundredths":0,"resting_order_id":null,"resting_hundredths":0}}));
        assert!(rehearse(serde_json::from_value(fixture).unwrap())
            .unwrap_err()
            .to_string()
            .contains("order outcome is unknown"));
    }
}
