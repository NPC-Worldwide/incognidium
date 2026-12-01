use incognidium_css::parse_css;
use incognidium_html::parse_html;
use incognidium_layout::{flatten_layout, layout_with_images, ImageSizes};
use incognidium_paint::ImageData;
use incognidium_shell::{collect_scripts, execute_scripts_on_doc};
use incognidium_style::resolve_styles;
use std::collections::HashMap;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let html_path = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "/tmp/page.html".to_string());
    let url = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "https://example.com/".to_string());

    let html = std::fs::read_to_string(&html_path).expect("read html");
    let mut doc = parse_html(&html);
    let scripts = collect_scripts(&doc, &url);
    let mut image_cache: HashMap<String, ImageData> = HashMap::new();
    doc = execute_scripts_on_doc(doc, &scripts, &mut image_cache, &url, 1024.0, 2000.0);

    let mut css_text = String::new();
    css_text.push_str(&doc.collect_style_text_skip_noscript());
    let stylesheet = parse_css(&css_text);

    let styles = resolve_styles(&doc, &stylesheet, 1024.0, 2000.0);
    let image_sizes = ImageSizes::default();
    let layout_root = layout_with_images(&doc, &styles, 1024.0, 2000.0, &image_sizes);
    let flat_boxes = flatten_layout(&layout_root, 0.0, 0.0, &styles);

    let mut out = format!("layout dump: boxes={}\n", flat_boxes.len());
    for (i, b) in flat_boxes.iter().enumerate() {
        let text = b.text.as_deref().unwrap_or("");
        let preview: String = text.chars().take(80).collect();
        out.push_str(&format!(
            "[{}] {:?} pos=({:.1},{:.1}) size=({:.1}x{:.1}) text={:?} img={:?} link={:?} clip={:?}\n",
            i,
            b.box_type,
            b.x,
            b.y,
            b.width,
            b.height,
            preview,
            b.image_src.as_deref().unwrap_or(""),
            b.link_href.as_deref().unwrap_or(""),
            b.clip
        ));
    }
    let out_path = "/tmp/render_to_png_dump.txt";
    std::fs::write(out_path, out).expect("write dump");
    println!("wrote {} ({} boxes)", out_path, flat_boxes.len());
}
