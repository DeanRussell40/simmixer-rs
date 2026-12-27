//! Reads the existing simmixer.json (read-only). Only what the engine needs.

use serde_json::Value;
use std::path::PathBuf;

pub struct ChannelCfg {
    pub knob: u32,
    pub name: String,
    pub source: String,
    pub eq_gains: [f64; 10],
    pub eq_headroom: bool,
    pub direct: bool,
}

/// The mic clean-up settings ("mic" in simmixer.json).
#[derive(Clone)]
pub struct MicCfg {
    pub on: bool,
    pub source: String,
    pub out: String,
    pub hpf: bool,
    pub nr_mode: String,
    pub nr_mix: f64,
    pub gate_on: bool,
    pub gate_db: f64,
    pub gain_db: f64,
    pub limiter: bool,
    pub leveller: bool,
    pub bypass: bool,
    pub eq_on: bool,
    pub eq_gains: [f64; 10],
    pub eq_headroom: bool,
}

pub struct Config {
    pub mic: MicCfg,
    pub popups: bool,
    pub speakers: String,
    pub boost: f64,
    pub knob_port: Option<String>,
    pub channels: Vec<ChannelCfg>,
    pub duck_on: bool,
    /// Requested render period in ms (engine_period_ms in json, else the
    /// device minimum).
    pub period_ms: Option<f64>,
    /// Allow exclusive output (engine_exclusive_out, default true).
    pub exclusive_out: bool,
    /// Admin task to run once just after Windows starts, to restart the cable
    /// drivers (engine_cable_reset_task; off when missing).
    pub cable_reset_task: Option<String>,
    /// Feed an exclusive output from our own queue (engine_own_queue,
    /// default true since 0.2.16); false = the driver's event-driven queue.
    pub own_queue: bool,
    /// How much our own queue keeps waiting, in ms (engine_queue_ms; default
    /// two requested periods plus 1 ms).
    pub queue_ms: Option<f64>,
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()))
}

pub fn load() -> Result<Config, String> {
    let path = home().join("simmixer.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("simmixer.json: {e}"))?;
    let prof_name = v["profile"].as_str().unwrap_or("Default");
    let prof = &v["profiles"][prof_name];
    if prof.is_null() {
        return Err(format!("profile '{prof_name}' missing"));
    }
    let mut channels = Vec::new();
    for c in prof["channels"].as_array().cloned().unwrap_or_default() {
        let mut g = [0.0f64; 10];
        if let Some(arr) = c["eq"]["gains"].as_array() {
            for (i, x) in arr.iter().take(10).enumerate() {
                g[i] = x.as_f64().unwrap_or(0.0).clamp(-12.0, 12.0);
            }
        }
        channels.push(ChannelCfg {
            knob: c["knob"].as_u64().unwrap_or(0) as u32,
            name: c["name"].as_str().unwrap_or("?").to_string(),
            source: c["source"].as_str().unwrap_or("").to_string(),
            eq_gains: g,
            eq_headroom: c["eq"]["headroom"].as_bool().unwrap_or(true),
            direct: c["direct"].as_bool().unwrap_or(false),
        });
    }
    let m = &v["mic"];
    let mut mg = [0.0f64; 10];
    if let Some(arr) = m["eq"]["gains"].as_array() {
        for (i, x) in arr.iter().take(10).enumerate() {
            mg[i] = x.as_f64().unwrap_or(0.0).clamp(-12.0, 12.0);
        }
    }
    let mic = MicCfg {
        on: m["on"].as_bool().unwrap_or(false),
        // SIMMIXER_MIC_SOURCE lets a test feed known audio through the chain
        source: std::env::var("SIMMIXER_MIC_SOURCE")
            .unwrap_or_else(|_| m["source"].as_str().unwrap_or("").to_string()),
        out: m["out"].as_str().unwrap_or("CABLE-D Input").to_string(),
        hpf: m["hpf"].as_bool().unwrap_or(true),
        nr_mode: m["nr_mode"].as_str().unwrap_or("neural").to_string(),
        nr_mix: m["nr_mix"].as_f64().unwrap_or(100.0),
        gate_on: m["gate_on"].as_bool().unwrap_or(true),
        gate_db: m["gate_db"].as_f64().unwrap_or(-50.0),
        gain_db: m["gain_db"].as_f64().unwrap_or(0.0),
        limiter: m["limiter"].as_bool().unwrap_or(true),
        leveller: m["leveller"].as_bool().unwrap_or(false),
        bypass: m["bypass"].as_bool().unwrap_or(false),
        eq_on: m["eq_on"].as_bool().unwrap_or(true),
        eq_gains: mg,
        eq_headroom: m["eq"]["headroom"].as_bool().unwrap_or(true),
    };
    Ok(Config {
        mic,
        popups: v["popups"].as_bool().unwrap_or(true),
        speakers: v["speakers"].as_str().unwrap_or("").to_string(),
        boost: prof["boost"].as_f64().unwrap_or(2.5),
        knob_port: v["knob_port"].as_str().map(|s| s.to_string()),
        channels,
        duck_on: prof["duck"]["on"].as_bool().unwrap_or(false),
        period_ms: v["engine_period_ms"].as_f64(),
        exclusive_out: v["engine_exclusive_out"].as_bool().unwrap_or(true),
        cable_reset_task: v["engine_cable_reset_task"].as_str().map(|s| s.to_string()),
        own_queue: v["engine_own_queue"].as_bool().unwrap_or(true),
        queue_ms: v["engine_queue_ms"].as_f64(),
    })
}
