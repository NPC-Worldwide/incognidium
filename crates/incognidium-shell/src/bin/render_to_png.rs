/// Render a URL to a PNG file for debugging
use std::collections::HashMap;

use incognidium_html::parse_html;
use incognidium_layout::{flatten_layout, layout_with_images, ImageSizes};
use incognidium_net::{fetch_url_fast, fetch_with_options, resolve_url};
use incognidium_paint::{paint_with_images_and_canvas, ImageData};
use incognidium_style::resolve_styles;

use incognidium_shell::{
    collect_scripts, engine_bridge::take_pending_form_submission, execute_scripts_and_drain,
    fetch_background_images, fetch_document_images, form_submission_to_fetch_request,
    propagate_canvas_background, rasterize_inline_svgs, resolve_styles_with_container_sizes,
};

fn trace_time(label: &str, start: std::time::Instant) {
    if std::env::var("INCOGNIDIUM_TRACE").is_ok() {
        eprintln!("[trace] {label}: {:.2}s", start.elapsed().as_secs_f64());
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let url = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "https://example.com".into());
    let output = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "/tmp/incognidium_render.png".into());
    // Optional: --text <path> to dump extracted text
    let text_output = args
        .iter()
        .position(|a| a == "--text")
        .and_then(|i| args.get(i + 1).cloned());
    // Optional: --dump-boxes <path> to dump the flat box list for debugging
    let dump_boxes_path = args
        .iter()
        .position(|a| a == "--dump-boxes")
        .and_then(|i| args.get(i + 1).cloned());
    // Optional: --wait <ms> to wait for JS rendering
    let wait_ms: u64 = args
        .iter()
        .position(|a| a == "--wait")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // Optional: --max-height <px> to cap the output PNG height (default 2000)
    let max_height: u32 = args
        .iter()
        .position(|a| a == "--max-height")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    // Optional: --viewport-width <px> to set the layout viewport width (default 1024)
    let explicit_viewport_width = args
        .iter()
        .position(|a| a == "--viewport-width")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok());
    // Optional: --no-js to skip script execution (matches Firefox no-JS comparison)
    let no_js = args.iter().any(|a| a == "--no-js");
    // Print the first 120 lines of this source file so the CLI argument
    // parsing section can be inspected directly in the render log.
    if let Ok(src) = std::fs::read_to_string(file!()) {
        eprintln!("--- source: first 120 lines ---");
        for line in src.lines().take(120) {
            eprintln!("{}", line);
        }
        eprintln!("--- end source ---");
    }

    eprintln!("Fetching {url}...");
    let t_fetch = std::time::Instant::now();
    let resp = match incognidium_shell::fetch_solving_challenges_engine(&url) {
        Ok(resp) => resp,
        Err(e) => {
            eprintln!("fetch failed: {e}");
            std::process::exit(1);
        }
    };

    trace_time("fetch document", t_fetch);
    eprintln!("Got {} bytes of HTML", resp.body.len());

    // Honor an explicit --viewport-width, otherwise fall back to a <meta
    // name="viewport" content="width=..."> directive so pages that declare a
    // layout viewport width are laid out at
    // the width they requested rather than the arbitrary 1024 default.
    // Use the resolved document URL for all subresource resolution so local
    // files passed as bare paths still resolve relative images, CSS, fonts,
    // and scripts against their actual file:// URL.
    let mut resp = resp;
    let mut base_url = resp.url.clone();
    let mut image_cache: HashMap<String, ImageData> = HashMap::new();

    // The layout pass uses a tall canvas so we can measure the full document
    // height, but `vh`/viewport-percentage lengths must resolve against the
    // real output viewport (max_height) to match a real browser window.
    let layout_height = 20000.0f32;
    let style_viewport_height = max_height as f32;

    // Parse, script, and optionally follow form submissions until the page
    // settles or we hit the navigation limit.
    let mut nav_count = 0usize;
    const MAX_FORM_NAVIGATIONS: usize = 3;
    let mut doc = loop {
        // Honor explicit --viewport-width, otherwise read <meta viewport> from
        // the current response body so navigated pages use their own layout
        // viewport width.
        let viewport_width: f32 = explicit_viewport_width.unwrap_or_else(|| {
            incognidium_shell::meta_viewport_width(&resp.body).unwrap_or(1024.0)
        });
        if viewport_width != 1024.0 {
            eprintln!("Using viewport width {viewport_width} (from meta viewport or CLI)");
        }

        let t_parse = std::time::Instant::now();
        let doc = parse_html(&resp.body);
        trace_time("parse HTML", t_parse);
        eprintln!("DOM: {} nodes", doc.nodes.len());

        // Collect scripts (inline + external)
        let scripts = collect_scripts(&doc, &base_url);
        eprintln!("Scripts: {} found", scripts.len());

        // Pre-script style/layout pass so JS geometry getters (offsetWidth,
        // offsetHeight, getBoundingClientRect, ...) can read real dimensions.
        // Scripts often run feature tests that branch on these values.
        if !no_js {
            let t_pre = std::time::Instant::now();
            let mut pre_css = fetch_external_css(&doc, &base_url);
            if no_js {
                pre_css.push_str(&doc.collect_style_text());
            } else {
                pre_css.push_str(&doc.collect_style_text_skip_noscript());
            }
            pre_css = incognidium_shell::strip_dark_mode_media_queries(&pre_css);
            let pre_sheet = incognidium_css::parse_css_with_viewport(
                &pre_css,
                viewport_width,
                style_viewport_height,
            );
            // Load @font-face rules from the pre-script stylesheet so the pre-layout
            // pass measures text with the fonts the page declares. Scripts that read
            // geometry (offsetWidth, getBoundingClientRect, ...) often branch on text
            // widths, and system-fallback metrics can cause them to enable broken
            // legacy fallback CSS.
            incognidium_css::webfonts::load_from_stylesheet(&pre_sheet, &base_url, &|base, src| {
                incognidium_net::resolve_url(base, src)
                    .ok()
                    .and_then(|u| incognidium_net::fetch_bytes(&u).ok())
                    .unwrap_or_default()
            });
            let pre_styles =
                resolve_styles(&doc, &pre_sheet, viewport_width, style_viewport_height);
            let pre_layout = layout_with_images(
                &doc,
                &pre_styles,
                viewport_width,
                style_viewport_height,
                &ImageSizes::new(),
            );
            trace_time("pre-script style/layout", t_pre);
            let metrics = build_layout_metrics(&pre_layout);
            incognidium_shell::engine_bridge::set_layout_metrics_cache(metrics);
            incognidium_shell::engine_bridge::set_layout_context(
                incognidium_shell::engine_bridge::LayoutContext {
                    css_text: pre_css,
                    viewport_width,
                    layout_height,
                    viewport_height: style_viewport_height,
                },
            );
        }

        let t_js = std::time::Instant::now();
        let doc = if !no_js && !scripts.is_empty() {
            let modified_doc = execute_scripts_and_drain(
                doc,
                &scripts,
                &mut image_cache,
                &base_url,
                viewport_width,
                style_viewport_height,
            );
            trace_time("JS execution", t_js);
            eprintln!(
                "JS executed, modified DOM: {} nodes",
                modified_doc.nodes.len()
            );
            modified_doc
        } else {
            trace_time("JS execution (skipped)", t_js);
            if no_js && !scripts.is_empty() {
                eprintln!("Skipping {} script(s) due to --no-js", scripts.len());
            }
            doc
        };

        if no_js {
            break doc;
        }

        match take_pending_form_submission() {
            Some(submission) if nav_count < MAX_FORM_NAVIGATIONS => {
                nav_count += 1;
                eprintln!("Form submission captured, navigating...");
                let request = form_submission_to_fetch_request(&submission, &base_url)
                    .expect("valid form action");
                match fetch_with_options(request) {
                    Ok(new_resp) => {
                        resp = new_resp;
                        base_url = resp.url.clone();
                        eprintln!(
                            "Form navigation {}/{} -> {} ({} bytes)",
                            nav_count,
                            MAX_FORM_NAVIGATIONS,
                            base_url,
                            resp.body.len()
                        );
                        continue;
                    }
                    Err(e) => {
                        eprintln!("Form submission fetch failed: {e}");
                        break doc;
                    }
                }
            }
            Some(_) => {
                eprintln!("Maximum form-navigation limit reached");
                break doc;
            }
            None => break doc,
        }
    };

    let viewport_width: f32 = explicit_viewport_width
        .unwrap_or_else(|| incognidium_shell::meta_viewport_width(&resp.body).unwrap_or(1024.0));

    // Fetch images from the page
    let fetched_images = fetch_document_images(&doc, &base_url);
    eprintln!("Images: {} fetched", fetched_images.len());
    for (src, data) in &fetched_images {
        image_cache.insert(src.clone(), data.clone());
    }

    // Fetch external CSS from <link rel="stylesheet"> tags
    let t_css = std::time::Instant::now();
    let mut css_text = fetch_external_css(&doc, &base_url);
    eprintln!("CSS: {} bytes from external stylesheets", css_text.len());

    let style_css = if no_js {
        doc.collect_style_text()
    } else {
        doc.collect_style_text_skip_noscript()
    };
    eprintln!("CSS: {} bytes from <style> blocks", style_css.len());
    css_text.push_str(&style_css);

    // Force light mode by dropping dark color-scheme media queries.
    css_text = incognidium_shell::strip_dark_mode_media_queries(&css_text);

    let stylesheet =
        incognidium_css::parse_css_with_viewport(&css_text, viewport_width, style_viewport_height);
    eprintln!("Parsed {} CSS rules", stylesheet.rules.len());
    // Load @font-face web fonts so text measurement and painting use the
    // fonts the page declares instead of the built-in fallbacks.
    incognidium_css::webfonts::load_from_stylesheet(&stylesheet, &base_url, &|base, src| {
        incognidium_net::resolve_url(base, src)
            .ok()
            .and_then(|u| incognidium_net::fetch_bytes(&u).ok())
            .unwrap_or_default()
    });
    trace_time("CSS fetch + parse + fonts", t_css);
    let t_styles = std::time::Instant::now();
    let mut styles = resolve_styles(&doc, &stylesheet, viewport_width, style_viewport_height);
    trace_time("style resolution", t_styles);

    let mut visible = 0usize;
    let mut hidden = 0usize;
    for (_nid, st) in &styles {
        if st.display == incognidium_style::Display::None {
            hidden += 1;
        } else {
            visible += 1;
        }
    }
    eprintln!("Styles: {visible} visible, {hidden} hidden");
    // Rasterize inline SVGs after styles are resolved so `currentColor` maps
    // to the computed element color and the layout engine sees them as
    // replaced `<img>` elements with explicit dimensions.
    rasterize_inline_svgs(
        &mut doc,
        &mut image_cache,
        Some(&mut styles),
        viewport_width,
        style_viewport_height,
        Some(&base_url),
    );

    // Build image sizes map for layout
    let mut image_sizes = ImageSizes::new();
    for (src, img) in &image_cache {
        image_sizes.insert(src.clone(), (img.intrinsic_width, img.intrinsic_height));
    }

    // First layout pass produces real container sizes so that
    // `@container` queries can be evaluated in the second style pass.
    let t_layout1 = std::time::Instant::now();
    let layout_root = layout_with_images(
        &doc,
        &styles,
        viewport_width,
        style_viewport_height,
        &image_sizes,
    );
    trace_time("first layout", t_layout1);
    let t_styles2 = std::time::Instant::now();
    styles = resolve_styles_with_container_sizes(
        &doc,
        &stylesheet,
        viewport_width,
        style_viewport_height,
        &layout_root,
        &styles,
    );
    trace_time("container style resolution", t_styles2);
    let t_layout2 = std::time::Instant::now();
    let layout_root = layout_with_images(
        &doc,
        &styles,
        viewport_width,
        style_viewport_height,
        &image_sizes,
    );
    trace_time("second layout", t_layout2);

    // Resolve and fetch CSS background images (sprites, icons, wordmarks) so
    // the paint pass can render them. This must happen after the final style
    // pass because those URLs only exist in computed styles.
    let t_bg = std::time::Instant::now();
    for (src, img) in fetch_background_images(&styles, &base_url) {
        image_cache.entry(src).or_insert(img);
    }
    trace_time("background images", t_bg);

    let t_flatten = std::time::Instant::now();
    let flat_boxes = flatten_layout(&layout_root, 0.0, 0.0, &styles);
    trace_time("flatten layout", t_flatten);
    eprintln!("{} flat boxes", flat_boxes.len());

    // Count text boxes
    let text_boxes: Vec<_> = flat_boxes.iter().filter(|b| b.text.is_some()).collect();
    eprintln!("{} text boxes", text_boxes.len());
    for tb in text_boxes.iter().take(10) {
        if let Some(ref t) = tb.text {
            let preview: String = t.chars().take(80).collect();
            eprintln!(
                "  [{:.0},{:.0} {}x{}] \"{}\"",
                tb.x, tb.y, tb.width, tb.height, preview
            );
        }
    }

    // Auto-size height to fit content (with 20px padding)
    let content_height = flat_boxes
        .iter()
        .map(|b| (b.y + b.height) as u32)
        .max()
        .unwrap_or(768)
        .max(200)
        + 20;
    let render_height = content_height.min(max_height);

    // Optional wait for JS rendering
    if wait_ms > 0 {
        eprintln!("Waiting {}ms for JS rendering...", wait_ms);
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
    }

    let canvas_bg = propagate_canvas_background(&doc, &styles);
    let t_paint = std::time::Instant::now();
    let pixmap = paint_with_images_and_canvas(
        &flat_boxes,
        &styles,
        viewport_width as u32,
        render_height,
        &image_cache,
        canvas_bg,
    );
    trace_time("paint", t_paint);
    pixmap.save_png(&output).expect("save png");
    eprintln!(
        "Saved to {output} ({}x{})",
        viewport_width as u32, render_height
    );

    // Extract and save text content. Skip text that is not painted
    // (`visibility: hidden`, `opacity: 0`, or `display: none`) so the dumped
    // text matches what a user actually sees.
    let mut all_text: Vec<(f32, f32, bool, bool, String)> = Vec::new();
    for fbox in &flat_boxes {
        if let Some(ref t) = fbox.text {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                let visible = styles
                    .get(&fbox.node_id)
                    .map(|s| {
                        s.display != incognidium_style::Display::None
                            && s.visibility == incognidium_style::Visibility::Visible
                            && s.opacity != 0.0
                    })
                    .unwrap_or(true);
                if visible {
                    all_text.push((
                        fbox.y,
                        fbox.x,
                        fbox.text_leading_space,
                        fbox.text_trailing_space,
                        trimmed.to_string(),
                    ));
                }
            }
        }
    }
    // Sort by position (top to bottom, left to right)
    all_text.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap()
            .then(a.1.partial_cmp(&b.1).unwrap())
    });

    // Merge into readable paragraphs (group text at same Y position into lines).
    // Insert a space between consecutive inline text boxes when the layout
    // flagged a leading whitespace boundary OR the previous box ended with a
    // trailing space, so "Tech / Reviews" extracted from pseudo-element content
    // keeps its spaces instead of becoming "Tech /Reviews".
    let mut lines: Vec<String> = Vec::new();
    let mut current_line = String::new();
    let mut last_y: f32 = -100.0;
    let mut last_trailing_space: bool = false;
    for (y, _x, leading_space, trailing_space, text) in &all_text {
        if (y - last_y).abs() > 4.0 {
            if !current_line.is_empty() {
                lines.push(std::mem::take(&mut current_line));
            }
        } else if !current_line.is_empty() && (*leading_space || last_trailing_space) {
            current_line.push(' ');
        }
        current_line.push_str(text);
        last_trailing_space = *trailing_space;
        last_y = *y;
    }
    if !current_line.is_empty() {
        lines.push(current_line);
    }

    let extracted_text = lines.join("\n");
    eprintln!("Extracted {} lines of text", lines.len());

    // Always print to stderr for piping
    if let Some(ref text_path) = text_output {
        std::fs::write(text_path, &extracted_text).expect("write text file");
        eprintln!("Text saved to {text_path}");
    }

    // Also print text to stdout (so it can be captured by the batch script)
    println!("{}", extracted_text);

    // Optional dump of the flat box list for debugging layout issues
    if let Some(ref path) = dump_boxes_path {
        dump_flat_boxes(path, &flat_boxes, &doc, &styles);
    }
}

fn build_layout_metrics(
    layout_root: &incognidium_layout::LayoutBox,
) -> std::collections::HashMap<
    incognidium_dom::NodeId,
    incognidium_shell::engine_bridge::LayoutMetrics,
> {
    use incognidium_layout::flatten_layout;
    let flat = flatten_layout(layout_root, 0.0, 0.0, &incognidium_style::StyleMap::new());
    let mut metrics: std::collections::HashMap<
        incognidium_dom::NodeId,
        incognidium_shell::engine_bridge::LayoutMetrics,
    > = std::collections::HashMap::new();
    for b in flat {
        let m = metrics.entry(b.node_id).or_default();
        // Flatten produces multiple boxes for a single node (e.g. wrapped
        // inline runs); keep the union bounding box as the offset values.
        m.offset_width = (m.offset_width as f32).max(b.width).round() as i32;
        m.offset_height = (m.offset_height as f32).max(b.height).round() as i32;
        // Treat the first encountered position as the bounding-client origin.
        if m.bounding_client_width == 0 && m.bounding_client_height == 0 {
            m.bounding_client_left = b.x.round() as i32;
            m.bounding_client_top = b.y.round() as i32;
        }
        m.bounding_client_width = m.offset_width;
        m.bounding_client_height = m.offset_height;
        // Client sizes exclude border/scrollbar; approximate with the same
        // border-box for now until padding/border are tracked separately.
        m.client_width = m.offset_width;
        m.client_height = m.offset_height;
        // Scroll sizes equal client sizes when no scrolling is implemented.
        m.scroll_width = m.client_width;
        m.scroll_height = m.client_height;
    }
    metrics
}

fn dump_flat_boxes(
    path: &str,
    flat_boxes: &[incognidium_layout::FlatBox],
    doc: &incognidium_dom::Document,
    styles: &incognidium_style::StyleMap,
) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).expect("create dump file");
    for b in flat_boxes {
        let node = doc.nodes.get(b.node_id);
        let (tag, class) = match node.map(|n| &n.data) {
            Some(incognidium_dom::NodeData::Element(el)) => (
                el.tag_name.clone(),
                el.get_attr("class").unwrap_or_default().to_string(),
            ),
            Some(incognidium_dom::NodeData::Text(_)) => ("#text".to_string(), String::new()),
            _ => ("#other".to_string(), String::new()),
        };
        let (bg, fg, style_info) = styles
            .get(&b.node_id)
            .map(|s| {
                let pos = format!("{:?}", s.position).to_lowercase();
                (
                    format!(
                        "#{:02x}{:02x}{:02x}",
                        s.background_color.r, s.background_color.g, s.background_color.b
                    ),
                    format!("#{:02x}{:02x}{:02x}", s.color.r, s.color.g, s.color.b),
                    format!(
                        "disp={:?} pos={} w={:?} h={:?} video_controls={}",
                        s.display, pos, s.width, s.height, b.video_controls
                    ),
                )
            })
            .unwrap_or_else(|| ("-".to_string(), "-".to_string(), "-".to_string()));
        let preview = b
            .text
            .as_ref()
            .map(|t| t.chars().take(60).collect::<String>().replace('\n', " "))
            .unwrap_or_default();
        writeln!(
            f,
            "node={} tag={} class={} [{:.1},{:.1} {:.1}x{:.1}] bg={} fg={} {} img={} text={}",
            b.node_id,
            tag,
            class,
            b.x,
            b.y,
            b.width,
            b.height,
            bg,
            fg,
            style_info,
            b.image_src.as_deref().unwrap_or(""),
            preview
        )
        .expect("write dump");
    }
    eprintln!("Dumped {} flat boxes to {path}", flat_boxes.len());
}

/// Fetch CSS from <link rel="stylesheet"> tags.
fn fetch_external_css(doc: &incognidium_dom::Document, base_url: &str) -> String {
    // Real stylesheets are often 300-600KB (bundled resets, design tokens,
    // breakpoints). Capping them at 256KB silently dropped the base
    // stylesheet on several sites and left mobile-only rules visible on a
    // desktop viewport.
    const MAX_CSS_SIZE: usize = 1024 * 1024; // 1MB per stylesheet
                                             // Cap total fetched CSS to avoid runaway memory on pages that link to a
                                             // huge number of stylesheets. 5MB is enough for large design-system bundles
                                             // while still protecting the renderer from multi-megabyte abuse.
    const MAX_TOTAL_CSS_SIZE: usize = 5 * 1024 * 1024;
    let mut css = String::new();
    let mut total_size = 0usize;
    // Shared across sheets so the same @import target is fetched only once.
    let mut seen_imports = std::collections::HashSet::new();

    for node in &doc.nodes {
        if total_size >= MAX_TOTAL_CSS_SIZE {
            break;
        }
        if let incognidium_dom::NodeData::Element(ref el) = node.data {
            if el.tag_name == "link" {
                let is_stylesheet = el
                    .get_attr("rel")
                    .map(|r| r.eq_ignore_ascii_case("stylesheet"))
                    .unwrap_or(false);
                if is_stylesheet {
                    if let Some(href) = el.get_attr("href") {
                        let resolved = match resolve_url(base_url, href) {
                            Ok(u) => u,
                            Err(_) => continue,
                        };
                        match fetch_url_fast(&resolved) {
                            Err(e) => {
                                eprintln!("Failed to fetch stylesheet {}: {}", resolved, e);
                            }
                            Ok(resp) => {
                                if resp.body.len() > MAX_CSS_SIZE {
                                    eprintln!(
                                        "Skipping stylesheet {}: {} bytes exceeds {} byte limit",
                                        resolved,
                                        resp.body.len(),
                                        MAX_CSS_SIZE
                                    );
                                } else if total_size + resp.body.len() > MAX_TOTAL_CSS_SIZE {
                                    eprintln!(
                                        "Skipping stylesheet {}: would exceed {} byte total CSS limit",
                                        resolved,
                                        MAX_TOTAL_CSS_SIZE
                                    );
                                } else {
                                    // Follow the sheet's @import rules so pages
                                    // loading design tokens through imports get
                                    // them applied.
                                    let mut with_imports = String::new();
                                    let mut resolve_and_fetch =
                                        |base: &str, href: &str| -> Option<(String, String)> {
                                            let resolved = resolve_url(base, href).ok()?;
                                            let resp = fetch_url_fast(&resolved).ok()?;
                                            if resp.status < 200 || resp.status >= 300 {
                                                return None;
                                            }
                                            Some((resolved, resp.body))
                                        };
                                    incognidium_shell::append_stylesheet_with_imports(
                                        &mut with_imports,
                                        &resp.body,
                                        &resolved,
                                        &mut resolve_and_fetch,
                                        &mut seen_imports,
                                        0,
                                    );
                                    // A stylesheet's `media` attribute gates when it
                                    // applies. Wrap the rules in an @media block so the
                                    // stylesheet parser evaluates the gate exactly like
                                    // an @media rule (print-only, dark color scheme, and
                                    // viewport ranges all resolve the same way).
                                    match el
                                        .get_attr("media")
                                        .map(|m| m.trim())
                                        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("all"))
                                    {
                                        Some(m) => {
                                            css.push_str(&format!("@media {} {{\n", m));
                                            css.push_str(&with_imports);
                                            css.push_str("\n}\n");
                                        }
                                        None => {
                                            css.push_str(&with_imports);
                                        }
                                    }
                                    total_size += with_imports.len();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    css
}
