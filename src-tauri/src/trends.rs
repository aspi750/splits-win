use crate::models::{
    classify_sport_family, ActivityRecord, AthleteConfig, DayRecord, SportFamily, UserProfile,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CachedFitEfficiencyMeta {
    pub median_active_pace_sec_per_100m: Option<f64>,
    pub median_swolf: Option<f64>,
    pub avg_power_w: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyLoadPoint {
    pub date: String,
    pub daily_load: f64,
    pub ctl: f64,
    pub atl: f64,
    pub tsb: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrentLoadSnapshot {
    pub ctl: f64,
    pub atl: f64,
    pub tsb: f64,
    pub ctl_delta_7d: f64,
    pub ctl_delta_28d: f64,
    pub atl_delta_7d: f64,
    pub form_band: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadSourceBreakdown {
    pub garmin_load_sessions: usize,
    pub trimp_fallback_sessions: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EfficiencyPoint {
    pub garmin_id: i64,
    pub date: String,
    pub name: String,
    pub ef: f64,
    pub rolling_trend: f64,
    pub power_ef: Option<f64>,
    pub power_rolling_trend: Option<f64>,
    pub swolf: Option<f64>,
    pub avg_hr: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SportEfficiencySeries {
    pub points: Vec<EfficiencyPoint>,
    pub latest_value: Option<f64>,
    pub delta_28d_pct: Option<f64>,
    pub metric_kind: String,
    pub latest_power_value: Option<f64>,
    pub power_delta_28d_pct: Option<f64>,
    pub latest_swolf: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SportEfficiencyCollection {
    pub running: SportEfficiencySeries,
    pub swimming: SportEfficiencySeries,
    pub cycling: SportEfficiencySeries,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitnessAndEfficiencyTrends {
    pub daily_load: Vec<DailyLoadPoint>,
    pub current: CurrentLoadSnapshot,
    pub load_sources: LoadSourceBreakdown,
    pub efficiency_by_sport: SportEfficiencyCollection,
}

pub fn classify_form_band(tsb: f64) -> &'static str {
    if tsb > 15.0 {
        "Transition"
    } else if tsb > 5.0 {
        "Fresh"
    } else if tsb >= -10.0 {
        "Optimal"
    } else if tsb >= -25.0 {
        "Productive"
    } else {
        "Overreaching"
    }
}

pub fn infer_is_female(config: &AthleteConfig, profile: Option<&UserProfile>) -> bool {
    let check = |s: &str| {
        let lower = s.trim().to_lowercase();
        lower.contains("women") || lower.contains("woman") || lower.contains("female")
    };
    if let Some(div) = config
        .objective
        .hybrid_profile
        .as_ref()
        .and_then(|h| h.division.as_deref())
    {
        if check(div) {
            return true;
        }
    }
    if let Some(div) = profile.and_then(|p| p.hyrox_config.division.as_deref()) {
        if check(div) {
            return true;
        }
    }
    false
}

fn parse_activity_date(raw: &str) -> Option<NaiveDate> {
    if let Some(prefix) = raw.get(..10) {
        if let Ok(d) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d") {
            return Some(d);
        }
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.date_naive())
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn median_f64(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    } else {
        Some(sorted[mid])
    }
}

pub fn compute_fitness_and_efficiency_trends(
    activities: &[ActivityRecord],
    days: &[DayRecord],
    config: &AthleteConfig,
    fit_cache: &HashMap<i64, CachedFitEfficiencyMeta>,
    is_female: bool,
    window_days: i64,
    today: NaiveDate,
) -> FitnessAndEfficiencyTrends {
    let clamped_window = window_days.clamp(1, 365);
    let min_valid_day = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap_or(today);

    let now_utc = today
        .and_hms_opt(12, 0, 0)
        .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
        .unwrap_or_else(Utc::now);

    let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
        .iter()
        .filter_map(|d| {
            NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
        })
        .collect();
    let resolved_rhr = config.resolved_resting_hr_baseline(&rhr_samples, now_utc);
    let rhr = resolved_rhr.map(|r| r.bpm as f64).unwrap_or(60.0);
    let max_hr = match config.specs.max_hr.map(|v| v as f64) {
        Some(v) if v > rhr => v,
        _ => 178.0,
    };
    let hr_denom = (max_hr - rhr).max(1.0);
    let sex_factor = if is_female { 1.67 } else { 1.92 };

    // 1. Daily Stress & Banister EWMA
    let mut daily_loads: HashMap<NaiveDate, f64> = HashMap::new();
    let mut oldest_day: Option<NaiveDate> = None;
    let mut garmin_load_sessions = 0usize;
    let mut trimp_fallback_sessions = 0usize;

    for act in activities {
        let Some(act_day) = parse_activity_date(&act.start_iso) else {
            continue;
        };
        if act_day < min_valid_day || act_day > today {
            continue;
        }
        oldest_day = Some(match oldest_day {
            Some(prev) => prev.min(act_day),
            None => act_day,
        });

        let active_sec = if act.moving_duration_sec > 0.0 {
            act.moving_duration_sec
        } else {
            act.duration_sec
        };
        let duration_min = (active_sec / 60.0).max(0.0);

        let stress = match act.training_load {
            Some(load) if load > 0.0 && load.is_finite() => {
                garmin_load_sessions += 1;
                load
            }
            _ => {
                let val = match act.average_hr {
                    Some(avg_hr) if avg_hr > 0.0 && avg_hr.is_finite() && duration_min > 0.0 => {
                        let raw_hrr = (avg_hr - rhr) / hr_denom;
                        let hrr = raw_hrr.clamp(0.05, 1.0);
                        duration_min * hrr * 0.64 * (sex_factor * hrr).exp()
                    }
                    _ => duration_min * 0.5,
                };
                if duration_min > 0.0 {
                    trimp_fallback_sessions += 1;
                }
                val
            }
        };
        *daily_loads.entry(act_day).or_insert(0.0) += stress;
    }

    let warmup_default_start = today - Duration::days(180);
    let series_start = oldest_day.unwrap_or(warmup_default_start).min(warmup_default_start);

    let mut full_daily: Vec<(NaiveDate, DailyLoadPoint)> = Vec::new();
    let mut ctl = 0.0;
    let mut atl = 0.0;
    let mut cursor = series_start;
    while cursor <= today {
        let daily_load = *daily_loads.get(&cursor).unwrap_or(&0.0);
        ctl = ctl + (daily_load - ctl) / 42.0;
        atl = atl + (daily_load - atl) / 7.0;
        let tsb = ctl - atl;
        full_daily.push((
            cursor,
            DailyLoadPoint {
                date: cursor.format("%Y-%m-%d").to_string(),
                daily_load: round1(daily_load),
                ctl: round1(ctl),
                atl: round1(atl),
                tsb: round1(tsb),
            },
        ));
        cursor += Duration::days(1);
    }

    let window_start = today - Duration::days(clamped_window - 1);
    let sliced_daily: Vec<DailyLoadPoint> = full_daily
        .iter()
        .filter(|(d, _)| *d >= window_start)
        .map(|(_, pt)| pt.clone())
        .collect();

    let count = full_daily.len();
    let latest_ctl = full_daily.last().map(|(_, p)| p.ctl).unwrap_or(0.0);
    let latest_atl = full_daily.last().map(|(_, p)| p.atl).unwrap_or(0.0);
    let latest_tsb = full_daily.last().map(|(_, p)| p.tsb).unwrap_or(0.0);
    let ctl_7d_ago = if count > 7 { full_daily[count - 1 - 7].1.ctl } else { 0.0 };
    let ctl_28d_ago = if count > 28 { full_daily[count - 1 - 28].1.ctl } else { 0.0 };
    let atl_7d_ago = if count > 7 { full_daily[count - 1 - 7].1.atl } else { 0.0 };

    let current = CurrentLoadSnapshot {
        ctl: latest_ctl,
        atl: latest_atl,
        tsb: latest_tsb,
        ctl_delta_7d: round1(latest_ctl - ctl_7d_ago),
        ctl_delta_28d: round1(latest_ctl - ctl_28d_ago),
        atl_delta_7d: round1(latest_atl - atl_7d_ago),
        form_band: classify_form_band(latest_tsb).to_string(),
    };

    // 2. Sport-Specific Aerobic Efficiency (EF)
    let mut dated_acts: Vec<(NaiveDate, &ActivityRecord)> = activities
        .iter()
        .filter_map(|a| {
            let d = parse_activity_date(&a.start_iso)?;
            if d >= min_valid_day && d <= today {
                Some((d, a))
            } else {
                None
            }
        })
        .collect();
    dated_acts.sort_by(|a, b| a.1.start_iso.cmp(&b.1.start_iso).then(a.1.garmin_id.cmp(&b.1.garmin_id)));

    struct RawEF {
        garmin_id: i64,
        date: String,
        day: NaiveDate,
        name: String,
        ef: f64,
        power_ef: Option<f64>,
        swolf: Option<f64>,
        avg_hr: f64,
    }

    struct RawCycling<'a> {
        act: &'a ActivityRecord,
        day: NaiveDate,
        date: String,
        title: String,
        avg_hr: f64,
        power_ef: Option<f64>,
        speed_ef: Option<f64>,
    }

    let mut run_raw: Vec<RawEF> = Vec::new();
    let mut swim_raw: Vec<RawEF> = Vec::new();
    let mut cycling_raw: Vec<RawCycling<'_>> = Vec::new();

    for (act_day, act) in dated_acts {
        let eff_sec = if act.moving_duration_sec > 0.0 {
            act.moving_duration_sec
        } else {
            act.duration_sec
        };
        let date_str = act_day.format("%Y-%m-%d").to_string();
        let family = classify_sport_family(&act.type_key);
        let title = if act.name.trim().is_empty() {
            family.display_name().to_string()
        } else {
            act.name.trim().to_string()
        };
        let cached = fit_cache.get(&act.garmin_id);
        let avg_power = act
            .average_power_w
            .filter(|p| *p > 0.0 && p.is_finite())
            .or_else(|| cached.and_then(|c| c.avg_power_w).filter(|p| *p > 0.0 && p.is_finite()));

        match family {
            SportFamily::Running => {
                let Some(avg_hr) = act.average_hr.filter(|h| *h > 0.0 && h.is_finite()) else {
                    continue;
                };
                if eff_sec < 900.0
                    || act.distance_m < 1500.0
                    || act.is_hyrox == Some(true)
                    || act.type_key.to_lowercase().contains("trail")
                {
                    continue;
                }
                let distance_km = act.distance_m / 1000.0;
                let elev_per_km = if distance_km > 0.0 {
                    act.elevation_gain_m / distance_km
                } else {
                    0.0
                };
                if elev_per_km >= 15.0 {
                    continue;
                }
                let m_per_min = act.distance_m / (eff_sec / 60.0);
                let pace_ef = m_per_min / avg_hr;
                let power_ef = avg_power.map(|w| w / avg_hr);
                run_raw.push(RawEF {
                    garmin_id: act.garmin_id,
                    date: date_str,
                    day: act_day,
                    name: title,
                    ef: pace_ef,
                    power_ef,
                    swolf: None,
                    avg_hr,
                });
            }
            SportFamily::Swimming => {
                let Some(avg_hr) = act.average_hr.filter(|h| *h > 0.0 && h.is_finite()) else {
                    continue;
                };
                if eff_sec < 600.0 || act.distance_m <= 0.0 {
                    continue;
                }
                let m_per_min = match cached
                    .and_then(|c| c.median_active_pace_sec_per_100m)
                    .filter(|p| *p > 0.0 && p.is_finite())
                {
                    Some(pace_100) => 6000.0 / pace_100,
                    None => act.distance_m / (eff_sec / 60.0),
                };
                let ef = m_per_min / avg_hr;
                swim_raw.push(RawEF {
                    garmin_id: act.garmin_id,
                    date: date_str,
                    day: act_day,
                    name: title,
                    ef,
                    power_ef: None,
                    swolf: cached.and_then(|c| c.median_swolf).map(round1),
                    avg_hr,
                });
            }
            SportFamily::Cycling => {
                let Some(avg_hr) = act.average_hr.filter(|h| *h > 0.0 && h.is_finite()) else {
                    continue;
                };
                if eff_sec < 900.0 {
                    continue;
                }
                let power_ef = avg_power.map(|w| w / avg_hr);
                let speed_kmh = if act.distance_m > 0.0 {
                    (act.distance_m / 1000.0) / (eff_sec / 3600.0)
                } else {
                    0.0
                };
                let speed_ef = if speed_kmh > 0.0 {
                    Some(speed_kmh / avg_hr)
                } else {
                    None
                };
                if power_ef.is_none() && speed_ef.is_none() {
                    continue;
                }
                cycling_raw.push(RawCycling {
                    act,
                    day: act_day,
                    date: date_str,
                    title,
                    avg_hr,
                    power_ef,
                    speed_ef,
                });
            }
            SportFamily::StrengthHiit | SportFamily::OtherCardio => continue,
        }
    }

    let cycling_has_power = cycling_raw.iter().any(|c| c.power_ef.is_some());
    let cycling_metric_kind = if cycling_has_power {
        "watts_per_hr"
    } else {
        "kmh_per_hr"
    };
    let cycling_items: Vec<RawEF> = cycling_raw
        .into_iter()
        .filter_map(|row| {
            let ef = if cycling_has_power {
                row.power_ef?
            } else {
                row.speed_ef?
            };
            Some(RawEF {
                garmin_id: row.act.garmin_id,
                date: row.date,
                day: row.day,
                name: row.title,
                ef,
                power_ef: None,
                swolf: None,
                avg_hr: row.avg_hr,
            })
        })
        .collect();

    let build_series = |items: Vec<RawEF>,
                        metric_kind: &str,
                        include_power: bool,
                        include_swolf: bool|
     -> SportEfficiencySeries {
        if items.is_empty() {
            return SportEfficiencySeries {
                points: Vec::new(),
                latest_value: None,
                delta_28d_pct: None,
                metric_kind: metric_kind.to_string(),
                latest_power_value: None,
                power_delta_28d_pct: None,
                latest_swolf: None,
            };
        }

        let mut full_points: Vec<(NaiveDate, EfficiencyPoint)> = Vec::with_capacity(items.len());
        for i in 0..items.len() {
            let item = &items[i];
            let trend_start = item.day - Duration::days(28);
            let mut sum = 0.0;
            let mut cnt = 0usize;
            let mut p_sum = 0.0;
            let mut p_cnt = 0usize;
            for j in 0..=i {
                if items[j].day >= trend_start && items[j].day <= item.day {
                    sum += items[j].ef;
                    cnt += 1;
                    if let Some(pef) = items[j].power_ef {
                        p_sum += pef;
                        p_cnt += 1;
                    }
                }
            }
            let rolling = if cnt > 0 { sum / cnt as f64 } else { item.ef };
            let power_rolling = if include_power && item.power_ef.is_some() && p_cnt > 0 {
                Some(round3(p_sum / p_cnt as f64))
            } else {
                None
            };

            full_points.push((
                item.day,
                EfficiencyPoint {
                    garmin_id: item.garmin_id,
                    date: item.date.clone(),
                    name: item.name.clone(),
                    ef: round3(item.ef),
                    rolling_trend: round3(rolling),
                    power_ef: item.power_ef.map(round3),
                    power_rolling_trend: power_rolling,
                    swolf: if include_swolf { item.swolf } else { None },
                    avg_hr: round1(item.avg_hr),
                },
            ));
        }

        let cutoff_28 = today - Duration::days(28);
        let cutoff_56 = today - Duration::days(56);

        let compute_delta = |extract: fn(&EfficiencyPoint) -> Option<f64>| -> Option<f64> {
            let recent: Vec<f64> = full_points
                .iter()
                .filter(|(d, _)| *d >= cutoff_28 && *d <= today)
                .filter_map(|(_, p)| extract(p))
                .collect();
            let prior: Vec<f64> = full_points
                .iter()
                .filter(|(d, _)| *d >= cutoff_56 && *d < cutoff_28)
                .filter_map(|(_, p)| extract(p))
                .collect();
            if recent.len() < 2 || prior.len() < 2 {
                return None;
            }
            let recent_mean = recent.iter().sum::<f64>() / recent.len() as f64;
            let prior_mean = prior.iter().sum::<f64>() / prior.len() as f64;
            if prior_mean <= 0.0 {
                return None;
            }
            Some(round1(((recent_mean - prior_mean) / prior_mean) * 100.0))
        };

        let sliced: Vec<EfficiencyPoint> = full_points
            .iter()
            .filter(|(d, _)| *d >= window_start)
            .map(|(_, p)| p.clone())
            .collect();
        let latest_value = full_points.last().map(|(_, p)| p.ef);
        let latest_power_value = if include_power {
            full_points.iter().rev().find_map(|(_, p)| p.power_ef)
        } else {
            None
        };
        let power_delta_28d_pct = if include_power {
            compute_delta(|p| p.power_ef)
        } else {
            None
        };
        let latest_swolf = if include_swolf {
            full_points.iter().rev().find_map(|(_, p)| p.swolf)
        } else {
            None
        };

        SportEfficiencySeries {
            points: sliced,
            latest_value,
            delta_28d_pct: compute_delta(|p| Some(p.ef)),
            metric_kind: metric_kind.to_string(),
            latest_power_value,
            power_delta_28d_pct,
            latest_swolf,
        }
    };

    let running = build_series(run_raw, "m_per_min_per_hr", true, false);
    let swimming = build_series(swim_raw, "m_per_min_per_hr", false, true);
    let cycling = build_series(cycling_items, cycling_metric_kind, false, false);

    FitnessAndEfficiencyTrends {
        daily_load: sliced_daily,
        current,
        load_sources: LoadSourceBreakdown {
            garmin_load_sessions,
            trimp_fallback_sessions,
        },
        efficiency_by_sport: SportEfficiencyCollection {
            running,
            swimming,
            cycling,
        },
    }
}

pub fn format_compact_coach_summary(trends: &FitnessAndEfficiencyTrends) -> String {
    let cur = &trends.current;
    let ctl_sign = if cur.ctl_delta_28d >= 0.0 { "+" } else { "" };
    let mut lines = vec![format!(
        "Fitness CTL {:.1} (28d Δ {}{:.1}) · Fatigue ATL {:.1} · Form TSB {:+.1} ({}) [sources: {} Garmin load, {} TRIMP fallback]",
        cur.ctl,
        ctl_sign,
        cur.ctl_delta_28d,
        cur.atl,
        cur.tsb,
        cur.form_band,
        trends.load_sources.garmin_load_sessions,
        trends.load_sources.trimp_fallback_sessions
    )];

    let fmt_delta = |d: Option<f64>| -> String {
        match d {
            Some(v) => format!("{}{:.1}% 28d", if v >= 0.0 { "+" } else { "" }, v),
            None => "building baseline".to_string(),
        }
    };

    let run = &trends.efficiency_by_sport.running;
    if let Some(val) = run.latest_value {
        let mut line = format!(
            "- Running Pace EF: {:.3} m/min/bpm ({})",
            val,
            fmt_delta(run.delta_28d_pct)
        );
        if let Some(pwr) = run.latest_power_value {
            line.push_str(&format!(
                " · Power EF: {:.2} W/bpm ({})",
                pwr,
                fmt_delta(run.power_delta_28d_pct)
            ));
        }
        lines.push(line);
    }

    let swim = &trends.efficiency_by_sport.swimming;
    if let Some(val) = swim.latest_value {
        let swolf_part = swim
            .latest_swolf
            .map(|sw| format!(" · SWOLF {:.1}", sw))
            .unwrap_or_default();
        lines.push(format!(
            "- Swimming EF: {:.3} m/min/bpm ({}){}",
            val,
            fmt_delta(swim.delta_28d_pct),
            swolf_part
        ));
    }

    let bike = &trends.efficiency_by_sport.cycling;
    if let Some(val) = bike.latest_value {
        let unit = if bike.metric_kind == "watts_per_hr" {
            "W/bpm"
        } else {
            "km/h/bpm"
        };
        lines.push(format!(
            "- Cycling EF: {:.3} {} ({})",
            val,
            unit,
            fmt_delta(bike.delta_28d_pct)
        ));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(max_hr: i32, rhr: i32) -> AthleteConfig {
        let mut cfg = AthleteConfig::default();
        cfg.specs.max_hr = Some(max_hr);
        cfg.specs.resting_hr_baseline = Some(rhr);
        cfg
    }

    fn make_act(
        id: i64,
        name: &str,
        type_key: &str,
        start_iso: &str,
        distance_m: f64,
        duration_sec: f64,
        elevation_gain_m: f64,
        average_hr: Option<f64>,
        average_power_w: Option<f64>,
        training_load: Option<f64>,
        is_hyrox: Option<bool>,
    ) -> ActivityRecord {
        ActivityRecord {
            garmin_id: id,
            name: name.to_string(),
            type_key: type_key.to_string(),
            start_iso: start_iso.to_string(),
            distance_m,
            duration_sec,
            moving_duration_sec: duration_sec,
            elevation_gain_m,
            average_hr,
            max_hr: None,
            cadence_spm: None,
            training_load,
            average_power_w,
            shoe_name: None,
            gear_uuid: None,
            is_hyrox,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        }
    }

    #[test]
    fn ewma_and_trimp_fallback_match_contract() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 10).unwrap();
        let cfg = make_config(180, 60);

        let a1 = make_act(
            1,
            "Run",
            "running",
            "2026-06-08T08:00:00",
            10_000.0,
            3600.0,
            20.0,
            Some(140.0),
            None,
            Some(100.0),
            None,
        );
        let a2 = make_act(
            2,
            "Swim",
            "lap_swimming",
            "2026-06-10T08:00:00",
            2_000.0,
            3600.0,
            0.0,
            Some(150.0),
            None,
            None,
            None,
        );
        let a3 = make_act(
            3,
            "Strength",
            "strength_training",
            "2026-06-10T18:00:00",
            0.0,
            1800.0,
            0.0,
            None,
            None,
            None,
            None,
        );

        let trends = compute_fitness_and_efficiency_trends(
            &[a1, a2.clone(), a3],
            &[],
            &cfg,
            &HashMap::new(),
            false,
            30,
            today,
        );
        assert_eq!(trends.daily_load.len(), 30);
        assert_eq!(trends.load_sources.garmin_load_sessions, 1);
        assert_eq!(trends.load_sources.trimp_fallback_sessions, 2);

        let expected_trimp = 60.0 * 0.75 * 0.64 * (1.92_f64 * 0.75).exp() + 15.0;
        let last = trends.daily_load.last().unwrap();
        assert!((last.daily_load - round1(expected_trimp)).abs() < 0.15);

        let ctl2 = 100.0 / 42.0;
        let atl2 = 100.0 / 7.0;
        let ctl1 = ctl2 + (0.0 - ctl2) / 42.0;
        let atl1 = atl2 + (0.0 - atl2) / 7.0;
        let ctl0 = ctl1 + (expected_trimp - ctl1) / 42.0;
        let atl0 = atl1 + (expected_trimp - atl1) / 7.0;
        assert!((trends.current.ctl - round1(ctl0)).abs() < 0.15);
        assert!((trends.current.atl - round1(atl0)).abs() < 0.15);
        assert_eq!(trends.current.form_band, classify_form_band(trends.current.tsb));

        // Female k=1.67
        let female = compute_fitness_and_efficiency_trends(
            &[a2],
            &[],
            &cfg,
            &HashMap::new(),
            true,
            30,
            today,
        );
        let expected_female = 60.0 * 0.75 * 0.64 * (1.67_f64 * 0.75).exp();
        assert!((female.daily_load.last().unwrap().daily_load - round1(expected_female)).abs() < 0.15);

        assert_eq!(classify_form_band(16.0), "Transition");
        assert_eq!(classify_form_band(8.0), "Fresh");
        assert_eq!(classify_form_band(0.0), "Optimal");
        assert_eq!(classify_form_band(-20.0), "Productive");
        assert_eq!(classify_form_band(-30.0), "Overreaching");
    }

    #[test]
    fn sport_specific_ef_filtering_and_28d_delta() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 10).unwrap();
        let cfg = make_config(180, 60);

        let acts = vec![
            make_act(101, "Run P1", "running", "2026-05-01T08:00:00", 10_000.0, 3600.0, 30.0, Some(140.0), Some(280.0), Some(80.0), None),
            make_act(102, "Run P2", "running", "2026-05-08T08:00:00", 10_000.0, 3600.0, 30.0, Some(140.0), Some(280.0), Some(80.0), None),
            make_act(103, "Run R1", "running", "2026-05-25T08:00:00", 10_000.0, 3240.0, 30.0, Some(140.0), Some(308.0), Some(80.0), None),
            make_act(104, "Run R2", "running", "2026-06-04T08:00:00", 10_000.0, 3240.0, 30.0, Some(140.0), Some(308.0), Some(80.0), None),
            make_act(105, "Trail", "trail_running", "2026-06-04T10:00:00", 10_000.0, 3600.0, 30.0, Some(150.0), None, Some(80.0), None),
            make_act(106, "Hill", "running", "2026-06-05T08:00:00", 10_000.0, 3600.0, 160.0, Some(150.0), None, Some(80.0), None),
            make_act(107, "HYROX", "running", "2026-06-06T08:00:00", 8_000.0, 3000.0, 0.0, Some(165.0), None, Some(80.0), Some(true)),
            make_act(201, "Pool Swim", "lap_swimming", "2026-06-07T08:00:00", 3_000.0, 4500.0, 0.0, Some(125.0), None, None, None),
            make_act(301, "Power Ride", "cycling", "2026-06-08T08:00:00", 30_000.0, 3600.0, 200.0, Some(140.0), Some(210.0), Some(90.0), None),
            make_act(302, "Speed Ride", "cycling", "2026-06-09T08:00:00", 25_000.0, 3600.0, 50.0, Some(125.0), None, Some(60.0), None),
        ];
        let mut fit_cache = HashMap::new();
        fit_cache.insert(
            201,
            CachedFitEfficiencyMeta {
                median_active_pace_sec_per_100m: Some(120.0),
                median_swolf: Some(38.0),
                avg_power_w: None,
            },
        );

        let trends = compute_fitness_and_efficiency_trends(&acts, &[], &cfg, &fit_cache, false, 90, today);
        let run = &trends.efficiency_by_sport.running;
        assert_eq!(run.points.iter().map(|p| p.garmin_id).collect::<Vec<_>>(), vec![101, 102, 103, 104]);
        assert!((run.latest_value.unwrap() - 1.323).abs() < 0.002);
        assert!((run.delta_28d_pct.unwrap() - 11.1).abs() < 0.2);
        assert!((run.latest_power_value.unwrap() - 2.200).abs() < 0.005);
        assert!((run.power_delta_28d_pct.unwrap() - 10.0).abs() < 0.2);

        let swim = &trends.efficiency_by_sport.swimming;
        assert_eq!(swim.points.len(), 1);
        assert!((swim.latest_value.unwrap() - 0.400).abs() < 0.002);
        assert_eq!(swim.latest_swolf, Some(38.0));
        assert_eq!(swim.delta_28d_pct, None);

        let bike = &trends.efficiency_by_sport.cycling;
        assert_eq!(bike.metric_kind, "watts_per_hr");
        assert_eq!(bike.points.iter().map(|p| p.garmin_id).collect::<Vec<_>>(), vec![301]);
        assert!((bike.latest_value.unwrap() - 1.500).abs() < 0.002);
    }
}
