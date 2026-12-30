use super::*;

type Check<T = ()> = Result<T, &'static str>;

pub(super) fn check_settlement(history: &[Terminal], row: &Terminal, now: DateTime<Utc>) -> Check {
    let prior = history.last().ok_or("settlement without a position")?;
    let mut holdings = prior.state.positions();
    let (Some((ticker, amount)), None) = (holdings.next(), holdings.next()) else {
        return Err("settlement requires a single position");
    };
    let quantity = risk::fixed(amount, 2)
        .filter(|q| (1..=100).contains(q))
        .ok_or("invalid holding")?;
    let e = &row.evidence;
    let settlement: DateTime<Utc> =
        serde_json::from_value(e["settled_at"].clone()).map_err(|_| "invalid settlement time")?;
    let payout = match e["market_result"].as_str() {
        Some("yes") => quantity,
        Some("no") => 0,
        _ => return Err("missing binary result"),
    };
    let day = settlement.date_naive();
    let opening = history
        .iter()
        .find(|r| r.route.day == day)
        .map_or(quantity, |r| r.route.opening_risk_cents);
    if e["account_reconciled"] != true
        || e["settlement_checkpoint_recorded"] != true
        || e["settled_quantity_hundredths"] != quantity
        || e["payout_cents"] != payout
        || e["ticker"] != ticker
        || row.client_order_id != format!("settlement-{}", history.len())
        || row.intent.is_some()
        || row.route.lifecycle_entry
        || row.route.reserve_cents != 0
        || row.route.opening_risk_cents != opening
        || row.route.day != day
        || settlement > now
        || row.route.reserved_at_ms != Some(settlement.timestamp_millis())
        || prior
            .route
            .reserved_at_ms
            .is_none_or(|ms| ms >= settlement.timestamp_millis())
        || !row.state.same_account_as(&prior.state)
        || !row.state.is_flat_with_available_cash(0)
        || row
            .state
            .available_cents()
            .checked_sub(prior.state.available_cents())
            != Some(payout)
    {
        return Err("settlement differs from the journaled holding, clock or cash");
    }
    Ok(())
}

fn identifiers(review: &mut Review, row: &Terminal, e: &Evidence) -> Check {
    if row.client_order_id != e.client_order_id
        || !row
            .client_order_id
            .strip_prefix("strathub-route-")
            .is_some_and(valid_token)
    {
        return Err("invalid client order identity");
    }
    let Some(order) = &e.order else {
        if !e.fills.is_empty() || row.intent.is_none() {
            return Err("missing order without a durable intent or with recorded fills");
        }
        return Ok(());
    };
    if row.evidence["order"]["client_order_id"] != row.client_order_id
        || !row.evidence["order"]["ticker"]
            .as_str()
            .is_some_and(valid_token)
        || !matches!(order.status.as_str(), "executed" | "canceled")
        || risk::fixed(&order.remaining_count_fp, 2) != Some(0)
        || order.order_id.trim().is_empty()
        || !review.orders.insert(order.order_id.clone())
    {
        return Err("duplicate, conflicting or nonterminal venue order");
    }
    for value in row.evidence["fills"].as_array().ok_or("invalid fills")? {
        let id = value["fill_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or("missing fill ID")?;
        if value["order_id"] != order.order_id || !review.fills.insert(id.to_owned()) {
            return Err("unmatched or duplicate venue fill");
        }
    }
    Ok(())
}

fn terms(row: &Terminal, ticker: &str, before: &DemoCheckpoint) -> Check<(u8, Option<u16>)> {
    let entry = row.evidence.get("reconciled_entry");
    let reduction = row.evidence.get("reconciled_reduction");
    let position = row
        .state
        .positions()
        .find_map(|(key, q)| (ticker == key).then_some(q))
        .unwrap_or("0.00");
    if entry.is_some() != row.route.lifecycle_entry || (entry.is_some() && reduction.is_some()) {
        return Err("conflicting route kinds");
    }
    let cash = row
        .state
        .available_cents()
        .checked_sub(before.available_cents())
        .ok_or("invalid cash delta")?;
    if let Some(exit) = reduction {
        let price = exit["minimum_price_cents"]
            .as_u64()
            .filter(|v| (1..=99).contains(v))
            .ok_or("invalid exit floor")?;
        let quantity = exit["requested_hundredths"]
            .as_u64()
            .filter(|q| (1..=100).contains(q))
            .ok_or("invalid exit quantity")?;
        if exit["remaining_yes_contracts"] != position || exit["cash_change_cents"] != cash {
            return Err("exit summary disagrees with the checkpoint");
        }
        return Ok((price as u8, Some(quantity as u16)));
    }
    let price = row
        .route
        .reserve_cents
        .checked_sub(risk::FEE_RESERVE_CENTS)
        .filter(|v| (1..=99).contains(v))
        .ok_or("invalid entry reserve")?;
    if let Some(entry) = entry {
        if !before.is_flat_with_available_cash(0)
            || entry["maximum_price_cents"] != price
            || entry["acquired_yes_contracts"] != position
            || entry["cash_change_cents"] != cash
        {
            return Err("entry summary disagrees with the checkpoint");
        }
    }
    Ok((price as u8, None))
}

fn checked_intent(
    history: &[Terminal],
    row: &Terminal,
    e: &Evidence,
    before: &DemoCheckpoint,
    now: DateTime<Utc>,
) -> Check<Intent> {
    let ticker = row.evidence["order"]["ticker"]
        .as_str()
        .or_else(|| row.intent.as_ref().map(|i| i.ticker.as_str()))
        .filter(|t| valid_token(t))
        .ok_or("invalid route ticker")?;
    let (bid_cents, reduction) = terms(row, ticker, before)?;
    let submitted = e.expires_at.checked_sub(60).ok_or("invalid expiration")?;
    let reserved = match row.route.reserved_at_ms {
        Some(ms) => DateTime::from_timestamp_millis(ms),
        None => DateTime::from_timestamp(submitted, 0),
    }
    .filter(|t| t.timestamp() == submitted && *t <= now)
    .ok_or("inconsistent reservation time")?;
    let mut expected = if let Some(requested) = reduction {
        let (meta, held) = risk::authorize_reduction(history, before, ticker, reserved)
            .map_err(|_| "reduction violates risk limits")?;
        if requested > held {
            return Err("reduction exceeds the held quantity");
        }
        meta
    } else {
        risk::authorize(history, before, ticker, bid_cents, reserved)
            .map_err(|_| "entry violates risk limits")?
    };
    expected.lifecycle_entry = row.route.lifecycle_entry;
    expected.reserved_at_ms = row.route.reserved_at_ms;
    if expected != row.route {
        return Err("route reservation differs from replay");
    }
    let intent = Intent {
        version: 1,
        route: Some(expected),
        ticker: ticker.into(),
        client_order_id: row.client_order_id.clone(),
        bid_cents,
        reduce_quantity_hundredths: reduction,
        submitted_after: submitted - 30,
        expires_at: e.expires_at,
        baseline: before.clone(),
    };
    if let Some(saved) = row.intent.as_ref() {
        if saved != &intent
            || row.route.reserved_at_ms.is_none()
            || !row.evidence["recovered_while_halted"].is_boolean()
        {
            return Err("saved intent differs from the terminal record");
        }
        let end = row.evidence["reconciled_at_ms"]
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .filter(|end| *end >= reserved && *end <= now)
            .ok_or("invalid reconciliation time")?;
        if e.order.is_none()
            && (end.timestamp() < e.expires_at.saturating_add(30)
                || row.evidence["recovered_while_halted"] != true)
        {
            return Err("missing order requires recovery while halted after expiry");
        }
    }
    Ok(intent)
}

fn check_receipts(
    review: &mut Review,
    journal: &Journal,
    row: &Terminal,
    intent: &Intent,
    e: &Evidence,
) -> Check {
    let recovered = row.intent.is_some() && row.evidence["recovered_while_halted"] == true;
    if recovered {
        review.counts.recovered_while_halted += 1;
    }
    let path = failure_path(journal, row.route.sequence);
    if marker(&path).map_err(|_| "invalid failure evidence")? {
        let fault: SubmissionFailure = read(&path).map_err(|_| "unreadable failure evidence")?;
        if !recovered
            || fault.client_order_id != row.client_order_id
            || !row
                .route
                .reserved_at_ms
                .is_some_and(|at| at <= fault.observed_at_ms)
            || !row.evidence["reconciled_at_ms"]
                .as_i64()
                .is_some_and(|end| fault.observed_at_ms <= end)
        {
            return Err("submission failure does not match halted recovery");
        }
        match fault.failure {
            Failure::Transport => review.counts.recovered_transport_failures += 1,
            Failure::HttpStatus(400 | 422) if e.order.is_none() => {
                review.counts.recovered_order_rejections += 1
            }
            Failure::HttpStatus(_) if e.order.is_some() => {
                return Err("HTTP error with conflicting venue order")
            }
            Failure::HttpStatus(_) => {}
        }
    }
    if let Some(receipt) = review.receipts.remove(&row.client_order_id) {
        if receipt.expires_at != e.expires_at
            || intent.bid_cents != 1
            || row.route.lifecycle_entry
            || intent.reduce_quantity_hundredths.is_some()
            || !e.canceled_without_fill
            || !e
                .order
                .as_ref()
                .is_some_and(|order| order.order_id == receipt.order_id)
            || (row.intent.is_some() && !recovered)
        {
            return Err("restart receipt does not match a reconciled one-cent cancellation");
        }
        review.counts.matched_restart_receipts += 1;
    }
    if review
        .signal
        .as_ref()
        .is_some_and(|s| s.client_order_id == row.client_order_id)
    {
        let signal = review.signal.take().ok_or("missing strategy signal")?;
        let reserved = row.route.reserved_at_ms.ok_or("untimed strategy signal")?;
        let observed = DateTime::from_timestamp_millis(signal.observed_at_ms)
            .ok_or("invalid signal timestamp")?;
        let at = DateTime::from_timestamp_millis(reserved).ok_or("invalid route timestamp")?;
        let order = e
            .order
            .as_ref()
            .ok_or("no venue order for strategy signal")?;
        if !intent.baseline.is_flat_with_available_cash(0)
            || intent.ticker != signal.ticker
            || intent.bid_cents != signal.bid_cents
            || row.route.lifecycle_entry
            || intent.reduce_quantity_hundredths.is_some()
            || signal.received_at_ms > reserved
            || risk::fresh(observed, at).is_err()
        {
            return Err("strategy replay differs from the terminal route");
        }
        review.matched_strategy = Some(json!({
            "candidate": signal.candidate,
            "replay_verified": true,
            "replayed_original_build": signal.replayed_original_build,
            "venue_order_matched": true,
            "terminal_status": order.status,
            "filled_hundredths": risk::fixed(&order.fill_count_fp, 2),
            "bid_cents": signal.bid_cents,
        }));
    }
    Ok(())
}

pub(super) fn check_order(
    review: &mut Review,
    journal: &Journal,
    row: &Terminal,
    before: Option<&DemoCheckpoint>,
    now: DateTime<Utc>,
) -> Check {
    let e: Evidence =
        serde_json::from_value(row.evidence.clone()).map_err(|_| "invalid order evidence")?;
    identifiers(review, row, &e)?;
    let matches = before.is_none_or(|b| b == &row.state);
    let (fills_match, canceled) = reconcile_order(e.order.as_ref(), &e.fills, matches);
    if (e.order.is_some() && !fills_match)
        || e.fills_match_order != fills_match
        || e.canceled_without_fill != canceled
        || e.account_matches_baseline != matches
    {
        return Err("order, fills and checkpoint disagree");
    }
    review.counts.legacy_without_reservation_time +=
        usize::from(row.route.reserved_at_ms.is_none());
    review.counts.saved_intents += usize::from(row.intent.is_some());
    review.counts.unfilled_cancellations += usize::from(canceled);
    let Some(before) = before else {
        if !canceled
            || !row.state.is_flat_with_available_cash(0)
            || row.route.lifecycle_entry
            || row.evidence.get("reconciled_reduction").is_some()
            || row.route.opening_risk_cents != 0
            || !(risk::FEE_RESERVE_CENTS + 1..=risk::FEE_RESERVE_CENTS + 99)
                .contains(&row.route.reserve_cents)
            || row.evidence.get("reconciled_entry").is_some()
            || !e
                .expires_at
                .checked_sub(60)
                .and_then(|at| DateTime::from_timestamp(at, 0))
                .is_some_and(|reserved| reserved <= now && reserved.date_naive() == row.route.day)
        {
            return Err("original checkpoint required for initial non-passive route");
        }
        // A legacy first row cannot independently prove an unchanged starting balance.
        return Ok(());
    };
    let intent = checked_intent(&journal.entries[..row.route.sequence], row, &e, before, now)?;
    risk::verify_fill_transition(&intent, &e, &row.state, now)
        .map_err(|_| "invalid fill, price, fee or account transition")?;
    check_receipts(review, journal, row, &intent, &e)?;
    let Some(order) = e.order else {
        review.counts.absent_after_expiry += 1;
        return Ok(());
    };
    let filled = risk::fixed(&order.fill_count_fp, 2).ok_or("invalid fill quantity")?;
    if filled > 0 {
        let requested = intent.reduce_quantity_hundredths.map_or(100, i64::from);
        review.counts.partial_fills += usize::from(filled < requested);
        if intent.reduce_quantity_hundredths.is_some() {
            review.counts.bounded_reductions += 1;
        } else {
            review.counts.entry_fills += 1;
        }
    }
    Ok(())
}
