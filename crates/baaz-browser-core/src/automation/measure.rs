//! `browser_measure` and the captures of a walk (plan 101 V3, V4): what
//! Baaz itself reads off a page, with scripts of its own and never an
//! agent's.
//!
//! The answer is facts, each with a selector and a rectangle in the page's
//! CSS pixels; whether one is a fault is for whoever looks.

use std::path::{Path, PathBuf};
use std::time::Duration;

use baaz_core::walks::Step;
use serde_json::{json, Value};

use super::tools::{emulate, ensure_domains, evaluate, fit_png, load, settle, wait};
use super::Ctx;

/// How long a walk's step waits for its control or its text.
const STEP_WAIT: Duration = Duration::from_secs(10);
/// How much of a tall page a walk's capture shows, in CSS pixels: this, and
/// no more than [`TIMES`] its width, past which a phone's page would shrink
/// below reading when the picture is fitted.
const TALLEST: f64 = 2400.0;
const TIMES: f64 = 4.0;
/// The longest edge a walk's capture keeps.
const CAPTURE_EDGE: u32 = 2400;
/// Under this width a walk's page is a phone's.
const PHONE: u32 = 600;

/// Four facts of the page as it stands, a function body for `evaluate`.
const MEASURE: &str = include_str!("measure.js");

/// Press the control whose accessible name is `NAME`: whether there was one,
/// or where the page stands when that is not the project's own address
/// (`HOME`). Asked in the script that presses, so no page moves between.
const PRESS: &str = r#"
if (location.origin !== HOME) return location.origin;
const tidy = text => (text || '').replace(/\s+/g, ' ').trim().toLowerCase();
const want = tidy(NAME);
const named = el => tidy(el.getAttribute('aria-label') || (el.labels && el.labels[0] && el.labels[0].innerText)
  || (/^(submit|button|reset)$/.test(el.type) && el.localName === 'input' && el.value) || el.innerText || el.title || el.placeholder);
const controls = 'button,a[href],summary,select,label,input:not([type=hidden]),[role=button],[role=link],[role=tab],[role=menuitem],[role=option],[role=checkbox],[role=radio],[role=switch]';
const found = [...document.querySelectorAll(controls)].find(el => !el.disabled && el.checkVisibility() && named(el) === want);
if (!found) return false;
found.scrollIntoView({block: 'center'});
found.click();
return true;
"#;

/// `browser_measure`.
pub async fn measure(ctx: Ctx, _params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    evaluate(&ctx, MEASURE).await
}

/// One capture of a walk: `url` at `width`, after `steps`.
#[derive(Debug, Clone)]
pub struct Capture {
    pub url: String,
    pub width: u32,
    pub steps: Vec<Step>,
}

/// Open `capture.url` at its width, take its steps, and answer the picture
/// with the page's address, its uncaught errors and the facts of
/// [`measure`]. `Err` is why there is no picture: a page that did not load,
/// a step that found nothing, or one that left the project's own address.
pub async fn walk(ctx: Ctx, capture: Capture) -> Result<Value, String> {
    let Capture { url, width, steps } = capture;
    ensure_domains(&ctx).await?;
    let phone = width < PHONE;
    emulate(ctx.clone(), json!({"width": width, "height": if phone { 844 } else { 900 }})).await?;
    if phone {
        // As a phone lays it out: its viewport tag counts, at its density.
        ctx.call("Emulation.setDeviceMetricsOverride", json!({"width": width, "height": 844, "deviceScaleFactor": 2, "mobile": true})).await?;
    }
    ctx.tab.borrow_mut().log.mark_action();
    load(&ctx, &url).await?;
    settle(&ctx).await;
    for step in &steps {
        match step {
            Step::Click(name) => {
                let press = format!("const NAME = {};\nconst HOME = {};\n{PRESS}", Value::String(name.clone()), Value::String(origin(&url).to_owned()));
                let started = ctx.now();
                loop {
                    let pressed = evaluate(&ctx, &press).await?;
                    if let Some(at) = pressed.as_str() {
                        return Err(left_for(at));
                    }
                    if pressed == true {
                        break;
                    }
                    if ctx.now().duration_since(started) > STEP_WAIT {
                        return Err(format!("no control is named \"{name}\""));
                    }
                    ctx.sleep(Duration::from_millis(200)).await;
                }
                settle(&ctx).await;
            }
            Step::Wait(text) => {
                let waited = wait(ctx.clone(), json!({"text": text, "timeout_ms": STEP_WAIT.as_millis() as u64})).await;
                waited.map_err(|_| format!("\"{text}\" never showed"))?;
            }
        }
    }
    let facts = evaluate(&ctx, MEASURE).await?;
    let at = facts["url"].as_str().unwrap_or_default().to_owned();
    if origin(&at) != origin(&url) {
        return Err(left_for(origin(&at)));
    }
    let metrics = ctx.call("Page.getLayoutMetrics", json!({})).await?;
    let size = &metrics["cssContentSize"];
    let (page_width, page_height) = (size["width"].as_f64().unwrap_or(f64::from(width)), size["height"].as_f64().unwrap_or(900.0));
    let shown = page_height.min(TALLEST).min(f64::from(width) * TIMES);
    let clip = json!({"x": 0, "y": 0, "width": page_width, "height": shown, "scale": 1});
    let answer = ctx.call("Page.captureScreenshot", json!({"format": "png", "captureBeyondViewport": true, "clip": clip})).await?;
    let data = answer["data"].as_str().filter(|data| !data.is_empty()).ok_or("the page returned no image")?;
    let data = fit_png(data, CAPTURE_EDGE).map_or_else(|| data.to_owned(), |(data, _)| data);
    let errors: Vec<String> = ctx.tab.borrow().log.errors_json(true)["errors"].as_array().into_iter().flatten().filter_map(|e| e["text"].as_str()).map(str::to_owned).collect();
    Ok(json!({"image_base64": data, "url": at, "errors": errors, "facts": facts, "cut": (shown < page_height).then_some(shown as u32)}))
}

fn left_for(at: &str) -> String {
    format!("it left the project's own address for {at}")
}

/// `http://localhost:4000/trip?x` → `http://localhost:4000`.
fn origin(url: &str) -> &str {
    let from = url.find("://").map_or(0, |at| at + 3);
    url[from..].find(['/', '?', '#']).map_or(url, |end| &url[..from + end])
}

/// Write `rows`, a before and an after each, side by side into `out`: what a
/// lead or the person can take in at a glance. A picture that is not there
/// leaves its place grey. Blocking.
pub fn contact_sheet(rows: &[(Option<PathBuf>, Option<PathBuf>)], out: &Path) -> Result<(), String> {
    const CELL: u32 = 400;
    const TALL: u32 = 480;
    const GAP: u32 = 16;
    let open = |path: &Option<PathBuf>| image::open(path.as_ref()?).ok();
    let height = GAP + rows.len() as u32 * (TALL + GAP);
    let mut sheet = image::RgbaImage::from_pixel(GAP * 3 + CELL * 2, height, image::Rgba([255; 4]));
    for (row, (before, after)) in rows.iter().enumerate() {
        for (column, picture) in [open(before), open(after)].into_iter().enumerate() {
            let at = (i64::from(GAP + column as u32 * (CELL + GAP)), i64::from(GAP + row as u32 * (TALL + GAP)));
            let cell = match picture {
                // Its top, at the cell's width.
                Some(picture) => picture.resize(CELL, u32::MAX, image::imageops::FilterType::Triangle).crop_imm(0, 0, CELL, TALL).to_rgba8(),
                None => image::RgbaImage::from_pixel(CELL, TALL, image::Rgba([228, 228, 228, 255])),
            };
            image::imageops::overlay(&mut sheet, &cell, at.0, at.1);
        }
    }
    sheet.save_with_format(out, image::ImageFormat::Png).map_err(|why| why.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::{script, Job, TabHandle};
    use super::*;
    use base64::Engine as _;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(width, height, image::Rgb([9, 90, 200])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    /// A page at `at` that has `controls`, for a walk.
    fn page(at: &'static str, controls: &'static [&'static str]) -> impl FnMut(&str, &Value) -> Result<Value, String> {
        move |method, params| {
            let script = params["expression"].as_str().unwrap_or_default();
            Ok(match method {
                "Page.getLayoutMetrics" => json!({"cssContentSize": {"width": 390.0, "height": 9000.0}}),
                "Page.captureScreenshot" => {
                    assert_eq!(params["clip"]["height"], 1560.0, "a long page is its top, at a width that reads");
                    json!({"data": base64::engine::general_purpose::STANDARD.encode(png(8, 8))})
                }
                "Runtime.evaluate" if script.contains("const NAME") && !at.starts_with("http://localhost:4000") => {
                    assert!(script.contains("const HOME = \"http://localhost:4000\";") && script.contains("if (location.origin !== HOME) return"), "{script}");
                    json!({"result": {"value": origin(at)}})
                }
                "Runtime.evaluate" if script.contains("const NAME") => {
                    json!({"result": {"value": controls.iter().any(|name| script.contains(&format!("const NAME = \"{name}\"")))}})
                }
                "Runtime.evaluate" if script.contains("innerText || '').includes") => json!({"result": {"value": true}}),
                "Runtime.evaluate" => json!({"result": {"value": {"url": at, "overflow": {"by": 0}}}}),
                _ => json!({}),
            })
        }
    }

    fn walked(at: &'static str, controls: &'static [&'static str]) -> Result<Value, String> {
        let steps = vec![Step::Click("Open menu".into()), Step::Wait("Settings".into())];
        let capture = Capture { url: "http://localhost:4000/trip".into(), width: 390, steps };
        script::run(Job::new(TabHandle::default(), move |ctx| walk(ctx, capture)), page(at, controls)).1
    }

    #[test]
    fn a_capture_opens_presses_waits_measures_and_shoots() {
        let shot = walked("http://localhost:4000/trip#menu", &["Open menu"]).expect("captured");
        assert_eq!(shot["url"], "http://localhost:4000/trip#menu");
        assert!(shot["image_base64"].as_str().is_some_and(|data| !data.is_empty()));
        assert_eq!((&shot["errors"], &shot["facts"]["overflow"]["by"], &shot["cut"]), (&json!([]), &json!(0), &json!(1560)));
    }

    #[test]
    fn a_step_that_finds_nothing_or_leaves_the_project_is_no_capture() {
        assert_eq!(walked("http://localhost:4000/trip", &["Close"]), Err("no control is named \"Open menu\"".into()));
        assert_eq!(walked("https://pay.example/x", &["Open menu"]), Err("it left the project's own address for https://pay.example".into()));
    }

    #[test]
    fn an_origin_is_the_scheme_host_and_port() {
        for (url, is) in [("http://localhost:1/a?b", "http://localhost:1"), ("http://localhost:1?b", "http://localhost:1"), ("http://localhost:1", "http://localhost:1")] {
            assert_eq!(origin(url), is);
        }
    }

    #[test]
    fn a_contact_sheet_has_a_row_for_each_screen_and_grey_for_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("baaz-sheet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (shot, out) = (dir.join("a.png"), dir.join("contact.png"));
        std::fs::write(&shot, png(780, 3000)).unwrap();
        contact_sheet(&[(None, Some(shot.clone())), (Some(shot), None)], &out).expect("written");
        let sheet = image::open(&out).expect("a picture").to_rgba8();
        let at = |x, y| sheet.get_pixel(x, y).0;
        assert_eq!((sheet.width(), sheet.height()), (848, 1008));
        assert_eq!((at(100, 100), at(600, 100)), ([228, 228, 228, 255], [9, 90, 200, 255]));
        assert_eq!((at(100, 700), at(600, 700)), ([9, 90, 200, 255], [228, 228, 228, 255]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
