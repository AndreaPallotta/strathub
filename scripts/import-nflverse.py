#!/usr/bin/env python3
"""Build chronological benchmark-nfl-model inputs from local nflverse release files.

Historical decisions use play event times. No venue quotes or feed receipt times are
imputed. A release digest and publication timestamp bound when the labels were known.
"""

import argparse
import collections
import csv
import datetime as dt
import gzip
import hashlib
import itertools
import json
import re
import sys
from pathlib import Path

RELEASE = "https://github.com/nflverse/nflverse-data/releases/"
FIELDS = """game_id season season_type play_id play_type play_deleted qtr game_seconds_remaining
time_of_day desc home_team away_team total_home_score total_away_score home_score away_score
posteam defteam posteam_score defteam_score score_differential yardline_100 down ydstogo
home_timeouts_remaining away_timeouts_remaining home_wp wp""".split()


def timestamp_ms(value):
    stamp = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if stamp.utcoffset() is None:
        raise ValueError("expected a timestamp with an explicit offset")
    return int(stamp.timestamp() * 1000)


def verified_asset(path, release):
    if (release["html_url"] != RELEASE + "tag/pbp" or release["tag_name"] != "pbp"
            or release["draft"] is not False):
        raise ValueError("expected metadata for the public nflverse pbp release")
    season = re.fullmatch(r"play_by_play_(\d{4})\.csv\.gz", path.name)
    matches = [asset for asset in release["assets"] if asset["name"] == path.name]
    if not season or len(matches) != 1:
        raise ValueError(f"expected one matching nflverse season file for {path.name}")
    asset = matches[0]
    if (asset["state"] != "uploaded" or asset["size"] != path.stat().st_size
            or asset["browser_download_url"] != RELEASE + "download/pbp/" + path.name):
        raise ValueError(f"invalid release asset metadata for {path.name}")
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    if asset["digest"] != "sha256:" + checksum.hexdigest():
        raise ValueError(f"SHA-256 mismatch for {path.name}")
    available = max(timestamp_ms(release["published_at"]), timestamp_ms(asset["updated_at"]))
    if timestamp_ms(asset["created_at"]) > timestamp_ms(asset["updated_at"]):
        raise ValueError(f"inconsistent release dates for {path.name}")
    return {"season": season[1], "name": path.name, "asset_id": asset["id"],
            "digest": asset["digest"], "label_available_by_ms": available}


def plays(path, season):
    # Select columns by name. Some seasons contain hundreds of other fields.
    with gzip.open(path, "rt", encoding="utf-8-sig", newline="") as stream:
        reader = csv.reader(stream)
        header = next(reader, [])
        if any(header.count(k) != 1 for k in FIELDS):
            raise ValueError(f"missing or ambiguous play columns in {path.name}")
        indexes = [header.index(k) for k in FIELDS]
        for values in reader:
            if len(values) != len(header):
                raise ValueError(f"invalid row {reader.line_num} in {path.name}")
            play = dict(zip(FIELDS, (values[i] for i in indexes)))
            if play["season"] != season or not play["game_id"].startswith(season + "_"):
                raise ValueError("release filename and game season disagree")
            if play["season_type"] == "REG":
                yield play


def features(play):
    # Scoring plays change total_home_score and total_away_score on the same row.
    # Only possession-relative pre-play scores may enter the prediction.
    home, away = play["home_team"], play["away_team"]
    possession = play["posteam"]
    if {possession, play["defteam"]} != {home, away}:
        raise ValueError("unmapped possession")
    margin = int(play["posteam_score"]) - int(play["defteam_score"])
    if margin != int(play["score_differential"]):
        raise ValueError("inconsistent score")
    context = {"home_has_possession": possession == home}
    for name, field, low, high in (
        ("yards_to_end_zone", "yardline_100", 0, 100), ("down", "down", 1, 4),
        ("yards_to_go", "ydstogo", 0, 100), ("home_timeouts", "home_timeouts_remaining", 0, 3),
        ("away_timeouts", "away_timeouts_remaining", 0, 3),
    ):
        n = int(play[field])
        if not low <= n <= high:
            raise ValueError("out-of-range play context")
        context[name] = n
    return (margin if possession == home else -margin), context


def reference(play, observed):
    try:
        home = float(play["home_wp"])
        possession = float(play["wp"])
    except ValueError:
        return None
    oriented = possession if play["posteam"] == play["home_team"] else 1 - possession
    if not (0 <= home <= 1 and 0 <= possession <= 1 and abs(home - oriented) < 1e-5):
        return None
    return {"observed_at_ms": observed, "probability": home}


def observations(game, available, cutoff, paper_only, counts):
    final = game[-1]
    if final["desc"].strip() != "END GAME":
        counts["missing_final"] += 1
        return []
    teams = final["home_team"], final["away_team"]
    if not all(teams) or teams[0] == teams[1] or any(
        (p["home_team"], p["away_team"]) != teams for p in game
    ):
        raise ValueError(f"inconsistent teams for {final['game_id']}")
    home, away = int(final["total_home_score"]), int(final["total_away_score"])
    if (home, away) != (int(final["home_score"]), int(final["away_score"])):
        raise ValueError(f"final scores disagree for {final['game_id']}")
    if home == away:
        counts["tied_games"] += 1
        return []
    kickoff = next((p["time_of_day"] for p in game
                    if p["play_type"] == "kickoff" and p["play_deleted"] == "0"
                    and p["qtr"] == "1" and p["game_seconds_remaining"] == "3600"), None)
    if not kickoff:
        counts["missing_kickoff"] += 1
        return []
    start = timestamp_ms(kickoff)
    if start >= available:
        raise ValueError("release predates its game")
    if start < cutoff <= available:
        counts["training_games_excluded_for_label_timing"] += 1
        return []
    if paper_only and start >= cutoff:
        counts["historical_holdout_omitted"] += 1
        return []
    rows, ids = [], set()
    for p in game:
        if (p["play_type"] not in ("run", "pass") or p["play_deleted"] != "0"
                or p["qtr"] not in ("1", "2", "3", "4")):
            continue
        if not p["play_id"] or p["play_id"] in ids:
            raise ValueError(f"missing or repeated play in {p['game_id']}")
        ids.add(p["play_id"])
        try:
            when = timestamp_ms(p["time_of_day"])
            seconds = int(p["game_seconds_remaining"])
            if not start <= when < available or not 0 < seconds <= 3600:
                raise ValueError("invalid play time")
            margin, context = features(p)
        except ValueError:
            counts["skipped_plays_with_invalid_time_or_context"] += 1
            continue
        ref = reference(p, when)
        if ref is None:
            counts["plays_without_reference"] += 1
        rows.append({
            "game_id": p["game_id"], "play_id": p["play_id"], "kickoff_ms": start,
            "observed_at_ms": when, "decision_at_ms": when, "label_available_by_ms": available,
            "home_won": home > away, "home_score_margin": margin, "game_seconds_remaining": seconds,
            "play": context, "pregame_home_probability": None, "nflfastr_home_probability": ref,
        })
    if not rows:
        counts["no_usable_plays"] += 1
    else:
        split = "training" if start < cutoff else "holdout"
        counts[split + "_games"] += 1
        counts[split + "_plays"] += len(rows)
    return rows


def build(paths, release, cutoff, paper=None):
    counts, sources, rows, games = collections.Counter(), [], [], set()
    for path in sorted(paths):
        source = verified_asset(path, release)
        sources.append(source)
        for key, group in itertools.groupby(plays(path, source["season"]), lambda p: p["game_id"]):
            if key in games:
                raise ValueError(f"duplicate or non-contiguous game {key}")
            games.add(key)
            rows.extend(observations(list(group), source["label_available_by_ms"], cutoff,
                                     paper is not None, counts))
    metadata = {"sources": sources, "counts": dict(counts), "clock": "historical_play_event_time",
                "reference": "pre_play_home_wp_training_cutoff_unknown"}
    if paper is not None:
        if (paper["holdout_start_ms"] != cutoff or not paper["capture_evidence"]["verified_run_ids"]
                or not paper["rows"]):
            raise ValueError("expected a nonempty paper export with the same cutoff")
        for row in paper["rows"]:
            if (row["game_id"] in games or not cutoff <= row["kickoff_ms"] <= row["decision_at_ms"]
                    or row["decision_at_ms"] >= row["completed_at_ms"]):
                raise ValueError("paper games must be distinct and entirely in the holdout")
            rows.append(row)
        metadata["paper"] = paper["capture_evidence"]
    if not counts["training_games"] or (paper is None and not counts["holdout_games"]):
        raise ValueError("need a training release published before the cutoff and later games")
    rows.sort(key=lambda r: (r["kickoff_ms"], r["game_id"], r["decision_at_ms"]))
    return {"holdout_start_ms": cutoff, "historical_import": metadata, "rows": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("seasons", type=Path, nargs="+", help="local play_by_play_YYYY.csv.gz files")
    parser.add_argument("--release", type=Path, required=True, help="GitHub pbp release metadata JSON")
    parser.add_argument("--holdout-start-ms", type=int, required=True)
    parser.add_argument("--paper-holdout", type=Path, help="use only export-nfl-model rows for evaluation")
    args = parser.parse_args()
    try:
        release = json.loads(args.release.read_text(encoding="utf-8"))
        paper = json.loads(args.paper_holdout.read_text(encoding="utf-8")) if args.paper_holdout else None
        result = build(args.seasons, release, args.holdout_start_ms, paper)
    except (OSError, EOFError, ValueError, TypeError, KeyError, csv.Error) as exc:
        parser.error(str(exc))
    json.dump(result, sys.stdout, allow_nan=False, separators=(",", ":"))
    print()


if __name__ == "__main__":
    main()
