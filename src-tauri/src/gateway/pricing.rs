//! Model prices in layers: hand-checked Claude prices (`pricing.default.toml`), every
//! other provider's chat models generated from LiteLLM's public price list
//! (`pricing.providers.toml`, see `tools/gen-prices.py`) and refreshed from that list once a day
//! (`prices.json`), and the user's `pricing.toml` in the
//! app data folder on top. The user's file is created from the Claude defaults on first run and
//! re-read when it changes; a model it names replaces the built-in entry, so an install keeps
//! getting new built-in prices with each release.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::usage::Usage;

pub const DEFAULT_TOML: &str = include_str!("pricing.default.toml");
pub const PROVIDERS_TOML: &str = include_str!("pricing.providers.toml");

/// LiteLLM's public price list, which the built-in one is made from.
const LIST_URL: &str = "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
/// Its name for each provider KALYPSO supports, and what it puts before their models' names.
/// When two list a model, the first one's price counts.
const LITELLM_PROVIDERS: [(&str, &str); 10] = [
    ("openai", "openai/"),
    ("gemini", "gemini/"),
    ("deepseek", "deepseek/"),
    ("xai", "xai/"),
    ("mistral", "mistral/"),
    ("groq", "groq/"),
    ("cerebras", "cerebras/"),
    ("together_ai", "together_ai/"),
    ("fireworks_ai", "fireworks_ai/"),
    ("openrouter", "openrouter/"),
];
const MIN_FETCHED: usize = 100;
/// $ per million tokens. The cheapest chat models cost twice this; less is a mistake, or worse.
const MIN_PRICE: f64 = 0.01;
/// Far above any real price. An infinite one would turn into a cost of $0.
const MAX_PRICE: f64 = 1e5;
/// The least a cached token can cost next to a plain one. The best real discount is 0.02.
const MIN_CACHE_SHARE: f64 = 0.01;
const MAX_LIST: usize = 32 << 20;
const REFRESH_EVERY: Duration = Duration::from_secs(24 * 3600);

/// US dollars per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Writes to the 5-minute cache. Defaults to 1.25 × input.
    pub cache_write: Option<f64>,
    /// Writes to the 1-hour cache. Defaults to 2 × input.
    pub cache_write_1h: Option<f64>,
    /// Defaults to 0.1 × input.
    pub cache_read: Option<f64>,
    /// Higher rates once a prompt is longer than `above` tokens.
    pub long_context: Option<LongContext>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongContext {
    pub above: u64,
    pub input: f64,
    pub output: f64,
}

#[derive(Debug, Default, Deserialize)]
struct File {
    #[serde(default)]
    models: BTreeMap<String, Price>,
}

#[derive(Debug, Default)]
pub struct Table {
    models: BTreeMap<String, Price>,
}

impl Table {
    pub fn parse(text: &str) -> Result<Self, String> {
        let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
        Ok(Self { models: f.models })
    }

    /// The built-in layers: provider prices, then hand-checked Claude prices.
    pub fn builtin() -> Self {
        let mut t = Self::parse(PROVIDERS_TOML).expect("provider pricing parses");
        t.models.extend(Self::parse(DEFAULT_TOML).expect("default pricing parses").models);
        t
    }

    /// [`Self::builtin`] with a downloaded list between the two: newer than the release for other
    /// providers, under the hand-checked Claude prices. Budgets rest on these numbers, so a
    /// download can't make a model free (one only it knows stays unpriced, which a namespace can
    /// refuse) or cut a price the release knows to less than a tenth.
    fn builtin_with(fetched: Table) -> Self {
        let mut t = Self::parse(PROVIDERS_TOML).expect("provider pricing parses");
        for (name, price) in fetched.models {
            let believable = match t.models.get(&name) {
                Some(was) => price.input >= was.input / 10.0 && price.output >= was.output / 10.0,
                None => price.input >= MIN_PRICE && price.output >= MIN_PRICE,
            };
            if believable {
                t.models.insert(name, price);
            }
        }
        t.models.extend(Self::parse(DEFAULT_TOML).expect("default pricing parses").models);
        t
    }

    /// Chat models of the providers KALYPSO supports, from LiteLLM's list. The same rules as
    /// `tools/gen-prices.py`, which makes the built-in one.
    fn from_litellm(list: &serde_json::Value) -> Result<Self, String> {
        let list = list.as_object().ok_or("the price list isn't an object")?;
        let mut t = Self::default();
        for (provider, prefix) in LITELLM_PROVIDERS {
            for (key, v) in list {
                let text = |k: &str| v.get(k).and_then(|x| x.as_str());
                let name = key.strip_prefix(prefix).unwrap_or(key);
                if text("litellm_provider") != Some(provider)
                    || text("mode") != Some("chat")
                    || key.starts_with("ft:")
                    || name.starts_with("claude")
                    // `prefix*` is the price files' own pattern, never a model.
                    || name.contains('*')
                    || t.models.contains_key(name)
                {
                    continue;
                }
                // $ per token there, $ per million here.
                let rate = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| x * 1e6).filter(|x| (0.0..=MAX_PRICE).contains(x));
                let (Some(input), Some(output)) = (rate("input_cost_per_token"), rate("output_cost_per_token")) else { continue };
                // A rate too good to be true is left out, and the plain input price counts.
                let cached = |k: &str| rate(k).filter(|x| *x > 0.0 && *x >= input * MIN_CACHE_SHARE).or(Some(input));
                let long = rate("input_cost_per_token_above_200k_tokens").zip(rate("output_cost_per_token_above_200k_tokens"));
                t.models.insert(
                    name.to_string(),
                    Price {
                        input,
                        output,
                        cache_read: cached("cache_read_input_token_cost"),
                        cache_write: cached("cache_creation_input_token_cost"),
                        cache_write_1h: None,
                        long_context: long.filter(|(i, o)| *i >= input && *o >= output).map(|(input, output)| LongContext {
                            above: 200_000,
                            input,
                            output,
                        }),
                    },
                );
            }
        }
        // A list this short isn't the list.
        if t.models.len() < MIN_FETCHED {
            return Err(format!("the price list has only {} usable models", t.models.len()));
        }
        Ok(t)
    }

    /// This table with `over`'s models replacing or adding to its own.
    fn with(mut self, over: Table) -> Self {
        self.models.extend(over.models);
        self
    }

    /// Names as written in the file, including `prefix*` entries.
    pub fn models(&self) -> Vec<String> {
        self.models.keys().cloned().collect()
    }

    /// Exact name first, then the longest `prefix*` entry that matches.
    pub fn find(&self, model: &str) -> Option<&Price> {
        self.models.get(model).or_else(|| {
            self.models
                .iter()
                .filter_map(|(k, p)| k.strip_suffix('*').filter(|pre| model.starts_with(pre)).map(|pre| (pre.len(), p)))
                .max_by_key(|(n, _)| *n)
                .map(|(_, p)| p)
        })
    }

    /// Cost in millionths of a dollar, or `None` if the model has no price.
    pub fn cost_micros(&self, model: &str, u: &Usage) -> Option<i64> {
        let p = self.find(model)?;
        let prompt = u.input + u.cache_write_5m + u.cache_write_1h + u.cache_read;
        // Past the long-context threshold every input-side rate scales with input.
        let (input, output, scale) = match &p.long_context {
            Some(lc) if prompt > lc.above => (lc.input, lc.output, lc.input / p.input.max(f64::MIN_POSITIVE)),
            _ => (p.input, p.output, 1.0),
        };
        let write_5m = p.cache_write.unwrap_or(p.input * 1.25) * scale;
        let write_1h = p.cache_write_1h.unwrap_or(p.input * 2.0) * scale;
        let read = p.cache_read.unwrap_or(p.input * 0.1) * scale;
        // tokens × ($ per 1M tokens) = millionths of a dollar.
        let micros = u.input as f64 * input
            + u.output as f64 * output
            + u.cache_write_5m as f64 * write_5m
            + u.cache_write_1h as f64 * write_1h
            + u.cache_read as f64 * read;
        Some(micros.round() as i64)
    }
}

/// The table plus where it came from, reloaded when the file's mtime changes.
pub struct Pricing {
    path: Option<PathBuf>,
    /// The last downloaded list.
    fetched: Mutex<Option<BTreeMap<String, Price>>>,
    /// Whether the downloaded list applies: off with "Refresh model prices", so a list from
    /// before you turned it off can't hide newer prices that come with a release.
    use_fetched: std::sync::atomic::AtomicBool,
    state: Mutex<(Option<SystemTime>, std::sync::Arc<Table>)>,
}

impl Pricing {
    /// Use `<dir>/pricing.toml`, writing the defaults there if it does not exist.
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let path = dir.join("pricing.toml");
        if !path.exists() {
            std::fs::write(&path, DEFAULT_TOML)?;
        }
        let list = dir.join("prices.json");
        // A list downloaded before this build was installed is older than the prices built in.
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let stale = matches!((mtime(&list), std::env::current_exe().ok().and_then(|e| mtime(&e))), (Some(l), Some(b)) if l < b);
        let fetched = if stale { None } else { std::fs::read(&list).ok().and_then(|b| serde_json::from_slice(&b).ok()) };
        let p = Self {
            path: Some(path),
            fetched: Mutex::new(fetched),
            use_fetched: true.into(),
            state: Mutex::new((None, std::sync::Arc::new(Table::builtin()))),
        };
        p.table();
        Ok(p)
    }

    /// Built-in defaults only (tests).
    pub fn builtin() -> Self {
        Self {
            path: None,
            fetched: Mutex::new(None),
            use_fetched: true.into(),
            state: Mutex::new((None, std::sync::Arc::new(Table::builtin()))),
        }
    }

    fn base(&self) -> Table {
        if !self.use_fetched.load(std::sync::atomic::Ordering::Relaxed) {
            return Table::builtin();
        }
        match self.fetched.lock().expect("pricing mutex poisoned").clone() {
            Some(models) => Table::builtin_with(Table { models }),
            None => Table::builtin(),
        }
    }

    /// Follow the "Refresh model prices" setting: when it's off, the downloaded list is ignored.
    pub fn use_downloaded(&self, on: bool) {
        if self.use_fetched.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
            self.state.lock().expect("pricing mutex poisoned").0 = None;
        }
    }

    /// Download the list again when the last one is a day old. Returns how many models it
    /// prices, or `None` when there was nothing to do.
    pub async fn refresh(&self) -> Result<Option<usize>, String> {
        self.refresh_from(LIST_URL).await
    }

    async fn refresh_from(&self, url: &str) -> Result<Option<usize>, String> {
        let Some(file) = self.path.as_ref().map(|p| p.with_file_name("prices.json")) else { return Ok(None) };
        let age = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a < REFRESH_EVERY) {
            return Ok(None);
        }
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().map_err(|e| e.to_string())?;
        let mut res = http.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > MAX_LIST {
                return Err("the price list is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        let table = Table::from_litellm(&serde_json::from_slice(&body).map_err(|e| e.to_string())?)?;
        let n = table.models.len();
        let json = serde_json::to_vec(&table.models).map_err(|e| e.to_string())?;
        // Write then rename, so a crash never leaves half a list that looks fresh.
        let part = file.with_extension("json.part");
        std::fs::write(&part, json).and_then(|_| std::fs::rename(&part, &file)).map_err(|e| e.to_string())?;
        *self.fetched.lock().expect("pricing mutex poisoned") = Some(table.models);
        // Read again at the next request, with the user's file still on top.
        self.state.lock().expect("pricing mutex poisoned").0 = None;
        Ok(Some(n))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn table(&self) -> std::sync::Arc<Table> {
        let mut st = self.state.lock().expect("pricing mutex poisoned");
        let Some(path) = &self.path else { return st.1.clone() };
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if mtime.is_some() && mtime != st.0 {
            match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| Table::parse(&t)).map(|t| self.base().with(t)) {
                Ok(t) => {
                    tracing::info!(path = %path.display(), models = t.models.len(), "loaded pricing");
                    st.1 = std::sync::Arc::new(t);
                }
                // Keep the last good table; a typo should not zero everyone's costs.
                Err(e) => tracing::warn!(path = %path.display(), error = %e, "pricing.toml is invalid, keeping previous prices"),
            }
            st.0 = mtime;
        }
        st.1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_providers_are_priced_and_the_users_file_wins() {
        let t = Table::builtin();
        for m in ["gpt-5", "deepseek-chat", "gemini-2.5-pro", "grok-4.20"] {
            assert!(t.find(m).is_some(), "{m} has a built-in price");
        }
        // Cache reads come from the data, not the old 0.1 x input guess.
        for m in ["gpt-5", "deepseek-chat", "gemini-2.5-pro"] {
            assert!(t.find(m).unwrap().cache_read.is_some(), "{m} has its own cache-read price");
        }
        let over = Table::builtin().with(Table::parse("[models.\"gpt-5\"]\ninput = 9.0\noutput = 9.0\n").unwrap());
        assert_eq!(over.find("gpt-5").unwrap().input, 9.0);
        assert!(over.find("claude-fable-5").is_some(), "built-ins stay under the user's file");
    }

    fn list() -> serde_json::Value {
        let mut l = serde_json::json!({
            "gemini/new-flash": {"litellm_provider": "gemini", "mode": "chat", "input_cost_per_token": 3e-7, "output_cost_per_token": 2.5e-6,
                "cache_read_input_token_cost": 7.5e-8, "input_cost_per_token_above_200k_tokens": 6e-7, "output_cost_per_token_above_200k_tokens": 5e-6},
            "gpt-5": {"litellm_provider": "openai", "mode": "chat", "input_cost_per_token": 0.0, "output_cost_per_token": 0.0},
            "claude-opus-5-5": {"litellm_provider": "openrouter", "mode": "chat", "input_cost_per_token": 1.0, "output_cost_per_token": 1.0},
            "groq/free": {"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 0.0, "output_cost_per_token": 0.0},
            "groq/almost-free": {"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 1e-12, "output_cost_per_token": 1e-12},
            "groq/odd": {"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 1e-12, "cache_creation_input_token_cost": 1e-12,
                "input_cost_per_token_above_200k_tokens": 1e-12, "output_cost_per_token_above_200k_tokens": 1e-12},
            "groq/endless": {"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 1e305, "output_cost_per_token": 1e305},
            "groq/*": {"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 1e-12, "output_cost_per_token": 1e-12},
            "deepseek-chat": {"litellm_provider": "deepseek", "mode": "chat", "input_cost_per_token": 1e-12, "output_cost_per_token": 1e-12},
            "whisper-1": {"litellm_provider": "openai", "mode": "audio_transcription", "input_cost_per_token": 1.0, "output_cost_per_token": 1.0},
            "azure/x": {"litellm_provider": "azure", "mode": "chat", "input_cost_per_token": 1.0, "output_cost_per_token": 1.0},
        });
        for i in 0..MIN_FETCHED {
            l[format!("groq/m{i}")] = serde_json::json!({"litellm_provider": "groq", "mode": "chat", "input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6});
        }
        l
    }

    #[test]
    fn a_downloaded_list_updates_other_providers_only() {
        let fetched = Table::from_litellm(&list()).unwrap();
        assert!(["whisper-1", "azure/x", "x", "claude-opus-5-5"].iter().all(|m| !fetched.models.contains_key(*m)));
        let t = Table::builtin_with(fetched);
        let new = t.find("new-flash").unwrap();
        assert!((new.input - 0.3).abs() < 1e-9 && (new.cache_read.unwrap() - 0.075).abs() < 1e-9);
        assert_eq!(new.long_context.as_ref().map(|l| l.above), Some(200_000));
        assert_eq!(t.find("m1").unwrap().cache_read, Some(1.0), "no discount unless the list says so");
        assert!(t.find("gpt-5").unwrap().input > 0.0, "a paid model never becomes free");
        assert_eq!(t.find("deepseek-chat"), Table::builtin().find("deepseek-chat"), "nor nearly free");
        assert!(
            t.find("free").is_none() && t.find("almost-free").is_none() && t.find("endless").is_none() && t.find("anything-else").is_none(),
            "unknown models stay unpriced"
        );
        let odd = t.find("odd").unwrap();
        assert_eq!((odd.cache_read, odd.cache_write, &odd.long_context), (Some(1.0), Some(1.0), &None));
        assert_eq!(t.find("claude-opus-5-5"), Table::builtin().find("claude-opus-5-5"));
        assert!(Table::from_litellm(&serde_json::json!({})).is_err() && Table::from_litellm(&serde_json::json!([])).is_err());
    }

    #[tokio::test]
    async fn prices_refresh_once_a_day_under_the_users_file() {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        let app = axum::Router::new().route(
            "/list",
            axum::routing::get(move || {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { axum::Json(list()) }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pricing.toml"), "[models.m2]\ninput = 9.0\noutput = 9.0\n").unwrap();
        let p = Pricing::load(dir.path()).unwrap();
        assert!(p.table().find("m1").is_none());
        assert!(p.refresh_from(&format!("{url}/gone")).await.is_err());
        assert!(p.table().find("gpt-5").is_some(), "a failed download changes nothing");
        assert!(p.refresh_from(&format!("{url}/list")).await.unwrap().unwrap() > MIN_FETCHED);
        assert_eq!((p.table().find("m1").unwrap().input, p.table().find("m2").unwrap().input), (1.0, 9.0));
        assert_eq!(p.refresh_from(&format!("{url}/list")).await.unwrap(), None);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Kept for the next launch, online or not.
        assert!(Pricing::load(dir.path()).unwrap().table().find("m1").is_some());
    }

    fn usage(input: u64, output: u64) -> Usage {
        Usage { input, output, ..Default::default() }
    }

    #[test]
    fn defaults_parse_and_price_current_models() {
        let t = Table::parse(DEFAULT_TOML).unwrap();
        // 1M in + 1M out on Opus 5.5 = $4 + $20.
        assert_eq!(t.cost_micros("claude-opus-5-5", &usage(1_000_000, 1_000_000)), Some(24_000_000));
        assert_eq!(t.cost_micros("claude-sonnet-5-5", &usage(1_000, 500)), Some(2_000 + 5_000));
        assert!(t.cost_micros("gpt-unknown", &usage(1, 1)).is_none());
    }

    #[test]
    fn cache_rates_default_from_input() {
        let t = Table::parse("[models.m]\ninput = 10.0\noutput = 50.0\n").unwrap();
        let u = Usage { cache_write_5m: 1_000, cache_write_1h: 1_000, cache_read: 1_000, ..Default::default() };
        assert_eq!(t.cost_micros("m", &u), Some(12_500 + 20_000 + 1_000));
    }

    #[test]
    fn prefix_entries_and_longest_match() {
        let t = Table::parse("[models.\"a*\"]\ninput = 1.0\noutput = 1.0\n[models.\"ab*\"]\ninput = 2.0\noutput = 2.0\n").unwrap();
        assert_eq!(t.find("abc").unwrap().input, 2.0);
        assert_eq!(t.find("axe").unwrap().input, 1.0);
        assert!(t.find("b").is_none());
    }

    #[test]
    fn long_context_rates_apply_past_the_threshold() {
        let t = Table::parse("[models.h]\ninput = 0.1\noutput = 0.5\nlong_context = { above = 100, input = 0.5, output = 2.5 }\n").unwrap();
        assert_eq!(t.cost_micros("h", &usage(100, 10)), Some(10 + 5));
        assert_eq!(t.cost_micros("h", &usage(101, 10)), Some(51 + 25));
        let cached = Usage { input: 2, cache_read: 200, ..Default::default() };
        // 2 × 0.5 + 200 × (0.01 × 5) = 11.
        assert_eq!(t.cost_micros("h", &cached), Some(11));
    }

    #[test]
    fn reloads_on_change_and_keeps_last_good_table() {
        let dir = tempfile::tempdir().unwrap();
        let p = Pricing::load(dir.path()).unwrap();
        assert!(p.table().find("claude-opus-5-5").is_some());
        let path = p.path().unwrap().to_path_buf();

        std::fs::write(&path, "[models.mine]\ninput = 1.0\noutput = 2.0\n").unwrap();
        bump_mtime(&path);
        assert!(p.table().find("mine").is_some());

        std::fs::write(&path, "not toml [").unwrap();
        bump_mtime(&path);
        assert!(p.table().find("mine").is_some());
    }

    fn bump_mtime(path: &Path) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        let t = f.metadata().unwrap().modified().unwrap() + std::time::Duration::from_secs(5);
        f.set_modified(t).unwrap();
    }
}
