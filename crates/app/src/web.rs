//! Browser-only I/O: fetching the data over HTTP from the static host, and
//! saving exports as downloads.

use crate::data::{self, CountyData, Result, StateData};
use geo_core::package::Meta;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

fn js_err(what: &str, e: wasm_bindgen::JsValue) -> String {
    format!(
        "{what}: {}",
        e.as_string().unwrap_or_else(|| format!("{e:?}"))
    )
}

/// Start a GET for `url`; await the returned future for its bytes. Starting
/// several before awaiting any lets the browser download them in parallel.
fn start(url: &str) -> Result<JsFuture> {
    let w = web_sys::window().ok_or("no window")?;
    Ok(JsFuture::from(w.fetch_with_str(url)))
}

async fn finish(url: &str, f: JsFuture) -> Result<Vec<u8>> {
    let resp: web_sys::Response = f
        .await
        .map_err(|e| js_err(url, e))?
        .dyn_into()
        .map_err(|e| js_err(url, e))?;
    if !resp.ok() {
        return Err(format!("{url}: HTTP {}", resp.status()));
    }
    let buf = JsFuture::from(resp.array_buffer().map_err(|e| js_err(url, e))?)
        .await
        .map_err(|e| js_err(url, e))?;
    Ok(js_sys::Uint8Array::new(&buf).to_vec())
}

async fn fetch_all(
    base: &str,
    rels: &[String],
    progress: Option<&Mutex<(usize, usize)>>,
) -> Result<HashMap<String, Vec<u8>>> {
    let started: Vec<(String, String, JsFuture)> = rels
        .iter()
        .map(|r| {
            let url = format!("{base}/{r}");
            start(&url).map(|f| (r.clone(), url, f))
        })
        .collect::<Result<_>>()?;
    let mut out = HashMap::new();
    for (rel, url, f) in started {
        out.insert(rel, finish(&url, f).await?);
        if let Some(p) = progress {
            p.lock().unwrap().0 += 1;
        }
    }
    Ok(out)
}

fn getter(files: &HashMap<String, Vec<u8>>) -> impl Fn(&str) -> Result<Vec<u8>> + '_ {
    move |rel: &str| {
        files
            .get(rel)
            .cloned()
            .ok_or_else(|| format!("{rel} was not downloaded"))
    }
}

/// Fetch and parse the state view's data from `base` (e.g. "data").
pub async fn load_state(base: &str) -> Result<StateData> {
    let rels: Vec<String> = data::STATE_FILES.iter().map(|s| s.to_string()).collect();
    let mut files = fetch_all(base, &rels, None).await?;
    // The base map is optional: a site published without it still works.
    for rel in data::STATE_OPTIONAL {
        let url = format!("{base}/{rel}");
        if let Ok(f) = start(&url)
            && let Ok(b) = finish(&url, f).await
        {
            files.insert(rel.to_string(), b);
        }
    }
    data::parse_state(base, getter(&files))
}

/// Fetch and parse a county package: `meta.json` first, then everything it
/// lists in parallel.
pub async fn load_county(
    base: &str,
    slug: &str,
    progress: Arc<Mutex<(usize, usize)>>,
    ctx: egui::Context,
) -> Result<CountyData> {
    let dir = format!("{base}/{slug}");
    let meta_bytes = finish(
        &format!("{dir}/meta.json"),
        start(&format!("{dir}/meta.json"))?,
    )
    .await?;
    let meta: Meta =
        serde_json::from_slice(&meta_bytes).map_err(|e| format!("{slug}/meta.json: {e}"))?;
    let rels = data::county_files(&meta);
    *progress.lock().unwrap() = (0, rels.len());
    ctx.request_repaint();
    let files = fetch_all(&dir, &rels, Some(&progress)).await?;
    data::parse_county(slug, meta, getter(&files))
}

/// Offer `bytes` to the user as a download called `name`.
pub fn download(name: &str, bytes: &[u8], mime: &str) -> std::result::Result<(), String> {
    let arr = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::of1(&arr);
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(mime);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts)
        .map_err(|e| js_err("blob", e))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|e| js_err("url", e))?;
    let doc = web_sys::window()
        .and_then(|w| w.document())
        .ok_or("no document")?;
    let a: web_sys::HtmlAnchorElement = doc
        .create_element("a")
        .map_err(|e| js_err("anchor", e))?
        .dyn_into()
        .map_err(|e: web_sys::Element| js_err("anchor", e.into()))?;
    a.set_href(&url);
    a.set_download(name);
    a.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

/// Start downloads for the terrain chunks a split DEM has asked for. Each
/// chunk is tried twice; one that still fails stays coarse until a reload.
pub fn fetch_dem_chunks(
    base: &str,
    slug: &str,
    dem: &Arc<geo_core::package::Dem>,
    ctx: &egui::Context,
) {
    for key in dem.take_requests() {
        let url = format!("{base}/{slug}/{}", key.file());
        let (dem, ctx) = (dem.clone(), ctx.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let mut last = String::new();
            for _ in 0..2 {
                let got = match start(&url) {
                    Ok(f) => finish(&url, f).await,
                    Err(e) => Err(e),
                };
                match got.and_then(|b| dem.add_chunk(key, &b).map_err(|e| format!("{url}: {e}"))) {
                    Ok(()) => {
                        ctx.request_repaint();
                        return;
                    }
                    Err(e) => last = e,
                }
            }
            web_sys::console::warn_1(&format!("terrain chunk: {last}").into());
        });
    }
}
