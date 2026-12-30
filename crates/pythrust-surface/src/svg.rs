use super::{io, Engine, Reference, STANDARD};
use resvg::{tiny_skia, usvg};
use std::io::Read;

const LIMIT: usize = 256 * 1024;

fn invalid() -> io::Error {
    io::Error::other("Use a static SVG with outlined paths and shapes")
}

fn parse(bytes: &[u8]) -> io::Result<usvg::Tree> {
    use usvg::roxmltree::{Document, ParsingOptions};
    if bytes.len() > LIMIT {
        return Err(io::Error::other("SVG exceeds 256 KiB"));
    }
    let xml = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 4096,
        },
    )
    .map_err(|_| invalid())?;
    if !doc
        .root_element()
        .has_tag_name(("http://www.w3.org/2000/svg", "svg"))
    {
        return Err(invalid());
    }
    for node in doc.descendants() {
        if node.is_pi() {
            return Err(invalid());
        }
        if !node.is_element() {
            continue;
        }
        if node.ancestors().take(34).count() > 32
            || !matches!(
                node.tag_name().name(),
                "svg"
                    | "title"
                    | "desc"
                    | "defs"
                    | "g"
                    | "path"
                    | "rect"
                    | "line"
                    | "circle"
                    | "ellipse"
                    | "polygon"
                    | "polyline"
                    | "linearGradient"
                    | "radialGradient"
                    | "stop"
                    | "clipPath"
            )
            || node.attributes().any(|a| {
                a.name().starts_with("on")
                    || a.name() == "href"
                    || a.value().contains("url(")
                        && !a.value().split("url(").skip(1).all(|s| s.starts_with('#'))
            })
        {
            return Err(invalid());
        }
    }
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_xmltree(&doc, &options).map_err(|_| invalid())?;
    let size = tree.size();
    if size.width() > 1600.0 || size.height() > 1000.0 || tree.root().children().is_empty() {
        return Err(io::Error::other("Use a visible SVG up to 1600 x 1000"));
    }
    Ok(tree)
}

pub(super) fn load(path: &str) -> io::Result<String> {
    let file = std::path::Path::new(path);
    if !file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
        || !file.symlink_metadata()?.is_file()
    {
        return Err(io::Error::other("Choose a regular .svg file"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(file)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    let size = parse(&bytes)?.size().to_int_size();
    Ok(format!(
        "{}|{}|svg:{}",
        size.width(),
        size.height(),
        STANDARD.encode(bytes)
    ))
}

// Render the original vector at the destination resolution, even after a crop.
pub(super) fn render(payload: &str, target: Option<(i64, i64, i64)>) -> io::Result<Reference> {
    let (encoded, region) = payload.split_once(':').unwrap_or((payload, ""));
    if encoded.len() > LIMIT.div_ceil(3) * 4 || target.is_none() && payload.contains(':') {
        return Err(invalid());
    }
    let tree = parse(&STANDARD.decode(encoded).map_err(|_| invalid())?)?;
    let size = tree.size().to_int_size();
    let (sw, sh) = (size.width(), size.height());
    let [x, y, w, h] = if region.is_empty() {
        [0, 0, sw, sh]
    } else {
        let mut values = region
            .split(',')
            .map(|s| s.parse::<u32>().map_err(|_| invalid()));
        let mut rect = [0; 4];
        for slot in &mut rect {
            *slot = values.next().ok_or_else(invalid)??;
        }
        if values.next().is_some() {
            return Err(invalid());
        }
        rect
    };
    if w == 0 || h == 0 || x.saturating_add(w) > sw || y.saturating_add(h) > sh {
        return Err(invalid());
    }
    let (dw, dh, fit) = target.unwrap_or((sw.into(), sh.into(), 2));
    if !(1..=1600).contains(&dw) || !(1..=1000).contains(&dh) {
        return Err(invalid());
    }
    let mut sx = dw as f32 / w as f32;
    let mut sy = dh as f32 / h as f32;
    if fit != 2 {
        sx = if fit == 0 { sx.min(sy) } else { sx.max(sy) };
        sy = sx;
    }
    let ox = (dw as f32 - w as f32 * sx) * 0.5;
    let oy = (dh as f32 - h as f32 * sy) * 0.5;
    let transform = tiny_skia::Transform::from_row(
        sx * sw as f32 / tree.size().width(),
        0.,
        0.,
        sy * sh as f32 / tree.size().height(),
        ox - x as f32 * sx,
        oy - y as f32 * sy,
    );
    let mut pixmap = tiny_skia::Pixmap::new(dw as u32, dh as u32).ok_or_else(invalid)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let pixels = pixmap
        .pixels()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let px = (i % dw as usize) as f32 + 0.5;
            let py = (i / dw as usize) as f32 + 0.5;
            if px < ox || py < oy || px >= dw as f32 - ox || py >= dh as f32 - oy {
                return 0;
            }
            let c = p.demultiply();
            u32::from_be_bytes([c.alpha(), c.red(), c.green(), c.blue()])
        })
        .collect();
    Ok(Reference {
        width: dw as usize,
        pixels,
    })
}

// Keep the original XML, including gradients and group transforms. Temporary
// IDs connect anonymous source shapes to the renderer only during inspection.
fn set_attr(xml: &mut String, node: usvg::roxmltree::Node<'_, '_>, key: &str, value: &str) {
    if let Some(attr) = node.attribute_node(key) {
        xml.replace_range(attr.range_value(), value);
    } else {
        let pos = node.range().start + 1;
        let end = pos + xml[pos..].find([' ', '\n', '\t', '\r', '/', '>']).unwrap();
        xml.insert_str(end, &format!(" {key}=\"{value}\""));
    }
}

fn hit(path: &usvg::Path, x: f32, y: f32) -> bool {
    if !path.is_visible() {
        return false;
    }
    let mut mask = tiny_skia::Pixmap::new(1, 1).unwrap();
    let matrix = path.abs_transform().post_translate(-x, -y);
    let paint = tiny_skia::Paint::default();
    if let Some(fill) = path.fill() {
        let rule = match fill.rule() {
            usvg::FillRule::EvenOdd => tiny_skia::FillRule::EvenOdd,
            usvg::FillRule::NonZero => tiny_skia::FillRule::Winding,
        };
        mask.fill_path(path.data(), &paint, rule, matrix, None);
    }
    if let Some(stroke) = path.stroke() {
        mask.stroke_path(path.data(), &paint, &stroke.to_tiny_skia(), matrix, None);
    }
    mask.pixels()[0].alpha() > 0
}

fn pair(text: &str) -> io::Result<(i32, i32)> {
    let (a, b) = text.split_once(',').ok_or_else(invalid)?;
    let number = |s: &str| {
        s.parse::<i32>()
            .ok()
            .filter(|v| (-10000..=10000).contains(v))
            .ok_or_else(invalid)
    };
    Ok((number(a)?, number(b)?))
}

// A handle points to its anchor. Quadratics share a handle between both ends.
// Keep local coordinates for serialization and use artwork coordinates for input.
struct PathPoint {
    x: f64,
    y: f64,
    links: [i32; 2],
}

#[derive(Clone, Copy, Debug)]
struct Coord(f64, f64);

impl Coord {
    fn lerp(self, other: Self, t: f64) -> Self {
        Self(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
        )
    }

    fn distance(self, other: Self) -> f64 {
        (self.0 - other.0).hypot(self.1 - other.1)
    }

    fn near(self, other: Self) -> bool {
        (self.0 - other.0).abs() < 1e-8 && (self.1 - other.1).abs() < 1e-8
    }
}

// De Casteljau subdivision at the picked parameter, in local coordinates. The two
// resulting segments trace exactly the original line or Bézier curve.
fn subdivide(start: Coord, segment: &[Coord], t: f64) -> (Vec<Coord>, Vec<Coord>) {
    let mut row = vec![start];
    row.extend_from_slice(segment);
    let mut left = Vec::new();
    let mut right = Vec::new();
    while row.len() > 1 {
        right.push(*row.last().unwrap());
        row = row.windows(2).map(|p| p[0].lerp(p[1], t)).collect();
        left.push(row[0]);
    }
    right.reverse();
    (left, right)
}

fn join_segments(start: Coord, a: &[Coord], b: &[Coord]) -> Vec<Coord> {
    let end = *b.last().unwrap();
    if a.len() == b.len() && a.len() > 1 {
        // Recover the subdivision parameter from the tangent lengths at
        // the join. Accept the inverse only if every control point agrees.
        let joint = a[a.len() - 1];
        let left = joint.distance(a[a.len() - 2]);
        let right = joint.distance(b[0]);
        let t = if left > 0.0 && right > 0.0 {
            left / (left + right)
        } else {
            0.5
        };
        let mut original = vec![start.lerp(a[0], 1.0 / t)];
        if a.len() == 3 {
            original.push(end.lerp(b[1], 1.0 / (1.0 - t)));
        }
        original.push(end);
        let (l, r) = subdivide(start, &original, t);
        if l.iter()
            .chain(&r)
            .zip(a.iter().chain(b))
            .all(|(p, q)| p.near(*q))
        {
            return original;
        }
    }
    // For unrelated curves keep the surviving endpoints' outer tangents.
    if a.len() == 1 && b.len() == 1 {
        return vec![end];
    }
    let first = if a.len() > 1 { a[0] } else { start };
    let last = if b.len() > 1 { b[b.len() - 2] } else { end };
    vec![first, last, end]
}

// Find the nearest point in preview pixels, including the implicit
// closing edge. Keep the selected path's geometry in local SVG units.
fn project_anchor(
    commands: &[(char, std::ops::Range<usize>)],
    points: &[PathPoint],
    matrix: tiny_skia::Transform,
    click: (i32, i32),
) -> io::Result<String> {
    use kurbo::{CubicBez, Line, ParamCurveNearest, PathSeg, Point, QuadBez};
    let cursor = Point::new(click.0.into(), click.1.into());
    let mapped = |i: usize| {
        let p = &points[i];
        let mut pt = tiny_skia::Point::from_xy(p.x as f32, p.y as f32);
        matrix.map_point(&mut pt);
        Point::new(pt.x.into(), pt.y.into())
    };
    let mut first = 0;
    let mut previous = 0;
    let mut best = 36.0;
    let mut selected = None;
    for (cmd, range) in commands {
        if *cmd == 'M' {
            first = range.start;
            previous = first;
            continue;
        }
        let last = if *cmd == 'Z' { first } else { range.end - 1 };
        let a = mapped(previous);
        let b = mapped(last);
        let start = previous;
        previous = last;
        let segment = match *cmd {
            'Q' => PathSeg::Quad(QuadBez::new(a, mapped(range.start), b)),
            'C' => PathSeg::Cubic(CubicBez::new(
                a,
                mapped(range.start),
                mapped(range.start + 1),
                b,
            )),
            _ if a != b => PathSeg::Line(Line::new(a, b)),
            _ => continue,
        };
        let nearest = segment.nearest(cursor, 0.001);
        if nearest.distance_sq <= best && (0.000001..0.999999).contains(&nearest.t) {
            best = nearest.distance_sq;
            selected = Some((start, nearest.t));
        }
    }
    match selected {
        Some((id, t)) => edit_anchor(commands, points, id, Some(t)),
        None => Ok(String::new()),
    }
}

fn edit_anchor(
    commands: &[(char, std::ops::Range<usize>)],
    points: &[PathPoint],
    id: usize,
    parameter: Option<f64>,
) -> io::Result<String> {
    use std::fmt::Write;
    let at = commands
        .iter()
        .position(|(_, r)| r.contains(&id))
        .ok_or_else(invalid)?;
    let first = (0..=at)
        .rev()
        .find(|&j| commands[j].0 == 'M')
        .ok_or_else(invalid)?;
    let end = (at + 1..commands.len())
        .find(|&j| matches!(commands[j].0, 'M' | 'Z'))
        .unwrap_or(commands.len());
    let closed = commands.get(end).is_some_and(|c| c.0 == 'Z');
    let mut segments: Vec<Vec<Coord>> = commands
        .iter()
        .map(|(_, r)| points[r.clone()].iter().map(|p| Coord(p.x, p.y)).collect())
        .collect();
    let endpoint = |i: usize| {
        let p = &points[commands[i].1.end - 1];
        Coord(p.x, p.y)
    };
    let selected;
    if let Some(t) = parameter {
        let target = if points[id].links[0] >= 0 {
            at
        } else if at + 1 < end || closed {
            at + 1
        } else {
            at
        };
        if target <= first {
            return Err(io::Error::other("This subpath has no segment to split"));
        }
        let start = endpoint(target - 1);
        if target == end {
            let finish = endpoint(first);
            if start.near(finish) {
                return Err(io::Error::other("Closing edge has zero length"));
            }
            segments.insert(target, vec![start.lerp(finish, t)]);
        } else {
            let (left, right) = subdivide(start, &segments[target], t);
            segments[target] = left;
            segments.insert(target + 1, right);
        }
        selected = target;
    } else {
        if points[id].links[0] >= 0 {
            return Err(io::Error::other("Select a blue anchor to remove"));
        }
        if end - first <= if closed { 3 } else { 2 } {
            return Err(io::Error::other("Too few anchors to remove another"));
        }
        if at == first {
            segments[first] = vec![endpoint(first + 1)];
            segments.remove(first + 1);
            selected = first;
        } else {
            if at + 1 < end {
                segments[at + 1] =
                    join_segments(endpoint(at - 1), &segments[at], &segments[at + 1]);
            }
            segments.remove(at);
            selected = at - 1;
        }
    }
    let count: usize = segments.iter().map(Vec::len).sum();
    if count > 1024 {
        return Err(io::Error::other("This edit exceeds 1024 path points"));
    }
    let selected_id = segments[..=selected].iter().map(Vec::len).sum::<usize>() - 1;
    let split = parameter.is_some();
    let mut output = format!("{selected_id}|");
    for (j, segment) in segments.iter().enumerate() {
        let old = if split && j > selected {
            j - 1
        } else if !split && j > selected {
            j + 1
        } else {
            j
        };
        let code = if segment.is_empty() {
            'Z'
        } else if commands[old].0 == 'M' {
            'M'
        } else {
            ['Z', 'L', 'Q', 'C'][segment.len()]
        };
        output.push(code);
        for Coord(x, y) in segment {
            write!(output, " {x} {y}").unwrap();
        }
    }
    Ok(output)
}

fn path_points(d: &str, matrix: tiny_skia::Transform, edit: Option<&str>) -> io::Result<String> {
    use std::fmt::Write;
    use svgtypes::SimplePathSegment::*;
    let mut points = Vec::new();
    let mut commands = Vec::new();
    let mut start = 0;
    let mut previous = -1;
    for segment in svgtypes::SimplifyingPathParser::from(d) {
        let i = points.len() as i32;
        let mut point = |x: f64, y: f64, links| points.push(PathPoint { x, y, links });
        let anchor = [-1, -1];
        let command = match segment.map_err(|_| invalid())? {
            MoveTo { x, y } => {
                start = i;
                point(x, y, anchor);
                'M'
            }
            LineTo { x, y } => {
                point(x, y, anchor);
                'L'
            }
            Quadratic { x1, y1, x, y } => {
                point(x1, y1, [previous, i + 1]);
                point(x, y, anchor);
                'Q'
            }
            CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                point(x1, y1, [previous, -1]);
                point(x2, y2, [i + 2, -1]);
                point(x, y, anchor);
                'C'
            }
            ClosePath => 'Z',
        };
        if points.len() > 1024 {
            return Err(io::Error::other(
                "Use Path commands for more than 1024 points",
            ));
        }
        previous = if command == 'Z' {
            start
        } else {
            points.len() as i32 - 1
        };
        commands.push((command, i as usize..points.len()));
    }
    if points.is_empty() {
        return Err(invalid());
    }
    let mut output = String::new();
    if let Some(spec) = edit {
        if let Some((op, number)) = spec.split_once(':') {
            if op == "place" {
                return project_anchor(&commands, &points, matrix, pair(number)?);
            }
            if !matches!(op, "split" | "remove") {
                return Err(invalid());
            }
            return edit_anchor(
                &commands,
                &points,
                number.parse().map_err(|_| invalid())?,
                (op == "split").then_some(0.5),
            );
        }
        let (id, delta) = spec.split_once(',').ok_or_else(invalid)?;
        let id = id.parse::<usize>().map_err(|_| invalid())?;
        if id >= points.len() {
            return Err(invalid());
        }
        let (dx, dy) = pair(delta)?;
        let inv = matrix.invert().ok_or_else(invalid)?;
        let x = f64::from(inv.sx) * f64::from(dx) + f64::from(inv.kx) * f64::from(dy);
        let y = f64::from(inv.ky) * f64::from(dx) + f64::from(inv.sy) * f64::from(dy);
        for (command, range) in commands {
            output.push(command);
            for j in range {
                let p = &points[j];
                let (a, b) = if j == id || p.links.contains(&(id as i32)) {
                    (p.x + x, p.y + y)
                } else {
                    (p.x, p.y)
                };
                if !a.is_finite() || !b.is_finite() {
                    return Err(invalid());
                }
                write!(output, " {a} {b}").unwrap();
            }
        }
    } else {
        for p in points {
            let mut pos = tiny_skia::Point::from_xy(p.x as f32, p.y as f32);
            matrix.map_point(&mut pos);
            if !pos.x.is_finite() || !pos.y.is_finite() {
                return Err(invalid());
            }
            if !output.is_empty() {
                output.push('|');
            }
            write!(
                output,
                "{},{},{},{}",
                pos.x.round() as i32,
                pos.y.round() as i32,
                p.links[0],
                p.links[1]
            )
            .unwrap();
        }
    }
    Ok(output)
}

pub fn vector_shape(data: &str, index: i64, field: &str, value: &str) -> io::Result<String> {
    use usvg::roxmltree::{Document, ParsingOptions};
    let payload = data
        .strip_prefix("svg:")
        .filter(|s| s.len() <= LIMIT.div_ceil(3) * 4)
        .ok_or_else(invalid)?;
    let xml = String::from_utf8(STANDARD.decode(payload).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    parse(xml.as_bytes())?;
    let doc = Document::parse_with_options(
        &xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 4096,
        },
    )
    .map_err(|_| invalid())?;
    let shapes: Vec<_> = doc
        .descendants()
        .filter(|n| {
            n.is_element()
                && matches!(
                    n.tag_name().name(),
                    "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline" | "path"
                )
                && !n
                    .ancestors()
                    .any(|a| matches!(a.tag_name().name(), "defs" | "clipPath"))
        })
        .collect();
    let i = index as usize;
    let node = *shapes
        .get(i)
        .ok_or_else(|| io::Error::other("Choose a visible SVG shape"))?;
    let mut changed = xml.clone();
    if matches!(field, "split" | "remove") {
        let d = node.attribute("d").ok_or_else(invalid)?;
        let result = path_points(
            d,
            tiny_skia::Transform::identity(),
            Some(&format!("{field}:{value}")),
        )?;
        let (selected, path) = result.split_once('|').ok_or_else(invalid)?;
        let updated = vector_shape(data, index, "d", path)?;
        vector_shape(&updated, index, "points", "")?;
        return Ok(format!("{selected}|{updated}"));
    }
    if matches!(field, "info" | "hit" | "points" | "point" | "place") {
        for (j, n) in shapes.iter().enumerate().rev() {
            set_attr(&mut changed, *n, "id", &format!("pyr-shape-{j}"));
        }
        let tree = parse(changed.as_bytes())?;
        let size = tree.size().to_int_size();
        let lookup = |j: usize| tree.node_by_id(&format!("pyr-shape-{j}"));
        if matches!(field, "points" | "point" | "place") {
            let Some(usvg::Node::Path(path)) = lookup(i) else {
                return Err(io::Error::other("Select a visible path"));
            };
            let d = node.attribute("d").ok_or_else(invalid)?;
            if field == "place" {
                let (click, viewport) = value.split_once(';').ok_or_else(invalid)?;
                let (w, h) = pair(viewport)?;
                if w <= 0 || h <= 0 {
                    return Err(invalid());
                }
                let screen = path.abs_transform().post_scale(
                    w as f32 / size.width() as f32,
                    h as f32 / size.height() as f32,
                );
                let result = path_points(d, screen, Some(&format!("place:{click}")))?;
                if result.is_empty() {
                    return Ok(String::new());
                }
                let (selected, path) = result.split_once('|').ok_or_else(invalid)?;
                let updated = vector_shape(data, index, "d", path)?;
                vector_shape(&updated, index, "points", "")?;
                return Ok(format!("{selected}|{updated}"));
            }
            let result = path_points(d, path.abs_transform(), (field == "point").then_some(value))?;
            if field == "points" {
                return Ok(result);
            }
            return vector_shape(data, index, "d", &result);
        }
        if field == "hit" {
            let (x, y) = pair(value)?;
            for j in (0..shapes.len()).rev() {
                if let Some(usvg::Node::Path(p)) = lookup(j) {
                    if hit(p, x as f32, y as f32) {
                        return Ok(j.to_string());
                    }
                }
            }
            return Ok("-1".into());
        }
        let mut bounds = [0i32; 4];
        if let Some(n) = lookup(i) {
            let b = n.abs_stroke_bounding_box();
            let clamp = |v: f32, max: u32| v.round().clamp(0., max as f32) as i32;
            bounds = [
                clamp(b.left(), size.width()),
                clamp(b.top(), size.height()),
                clamp(b.right(), size.width()),
                clamp(b.bottom(), size.height()),
            ];
        }
        let mut out = vec![shapes.len().to_string(), node.tag_name().name().to_owned()];
        for key in ["fill", "stroke", "stroke-width", "opacity", "d"] {
            let attr = node.attribute(key).unwrap_or("");
            out.push(attr.replace(['|', '\n', '\r', '\t'], " "));
        }
        out.extend(bounds.iter().map(ToString::to_string));
        return Ok(out.join("|"));
    }
    let value = value.trim();
    let number = |max: f32| value.parse::<f32>().is_ok_and(|v| (0.0..=max).contains(&v));
    let valid = match field {
        "fill" | "stroke" => {
            value == "none"
                || (value.len() == 7
                    && value.starts_with('#')
                    && value[1..].bytes().all(|b| b.is_ascii_hexdigit()))
        }
        "stroke-width" => number(1000.0),
        "opacity" => number(1.0),
        "d" if node.has_tag_name("path") && !value.is_empty() && value.len() <= 65536 => {
            value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" .,-+".contains(&b))
                && svgtypes::PathParser::from(value).all(|segment| segment.is_ok())
                && svgtypes::PathParser::from(value).count() >= 2
        }
        "move" => true,
        _ => false,
    };
    if !valid {
        return Err(io::Error::other(
            "Check the color, width, opacity or path commands",
        ));
    }
    if node.attribute("style").is_some_and(|s| {
        s.split(';')
            .any(|p| p.split_once(':').is_some_and(|(k, _)| k.trim() == field))
    }) {
        return Err(io::Error::other(
            "This property uses inline CSS. Convert it to an SVG attribute first.",
        ));
    }
    if field == "move" {
        let (dx, dy) = pair(value)?;
        let shift = format!("translate({dx} {dy})");
        if let Some(attr) = node.attribute_node("transform") {
            changed.insert_str(attr.range_value().start, &format!("{shift} "));
        } else {
            set_attr(&mut changed, node, "transform", &shift);
        }
    } else {
        set_attr(&mut changed, node, field, value);
    }
    parse(changed.as_bytes())?;
    Ok(format!("svg:{}", STANDARD.encode(changed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(body: &str) -> String {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">{body}</svg>"#)
    }

    #[test]
    fn shape_edits_keep_groups_and_select_topmost_geometry() {
        let xml = document(
            r##"<defs><clipPath id="frame"><path d="M0 0H1V1Z"/></clipPath></defs><rect width="4" height="2"/><g transform="translate(2 0)"><path id="mark" fill='#ff0000' d="M0 0H2V2H0Z"/></g>"##,
        );
        let source = format!("svg:{}", STANDARD.encode(xml));
        assert_eq!(vector_shape(&source, 0, "hit", "2,1").unwrap(), "1");
        assert_eq!(vector_shape(&source, 0, "hit", "0,1").unwrap(), "0");
        assert_eq!(
            vector_shape(&source, 1, "info", "").unwrap(),
            "2|path|#ff0000||||M0 0H2V2H0Z|2|0|4|2"
        );
        let edited = vector_shape(&source, 1, "fill", "#00ff00").unwrap();
        let path = vector_shape(&edited, 1, "d", "M0 0H1V2H0Z").unwrap();
        let moved = vector_shape(&path, 1, "move", "-1,0").unwrap();
        let img = render(&moved[4..], None).unwrap();
        assert_eq!(
            img.pixels[..4],
            [0xff000000, 0xff00ff00, 0xff000000, 0xff000000]
        );
        for (field, value) in [
            ("d", "M0 0 bad"),
            ("fill", "url(other.svg)"),
            ("stroke", "' onclick='"),
            ("opacity", "NaN"),
            ("stroke-width", "-2"),
            ("move", "3,3) scale(5)"),
        ] {
            assert!(vector_shape(&source, 1, field, value).is_err());
        }
    }

    #[test]
    fn projected_splits_follow_the_view_and_preserve_curves() {
        let edit =
            |d: &str, op: &str| path_points(d, tiny_skia::Transform::identity(), Some(op)).unwrap();
        assert_eq!(edit("M0 0H100", "place:27,5"), "1|M 0 0L 27 0L 100 0");
        assert_eq!(edit("M0 0H100", "place:27,7"), "");
        assert_eq!(
            edit("M0 0H100V100ZM120 0H220", "place:20,20"),
            "3|M 0 0L 100 0L 100 100L 20 20ZM 120 0L 220 0"
        );
        assert_eq!(
            edit("M0 0H100M120 0H220", "place:200,0"),
            "3|M 0 0L 100 0M 120 0L 200 0L 220 0"
        );
        for (d, click) in [
            ("M0 0Q40 80 80 0", "place:20,30"),
            ("M0 0C0 80 80 80 80 0", "place:13,45"),
        ] {
            let split = edit(d, click);
            let (id, path) = split.split_once('|').unwrap();
            let joined = edit(path, &format!("remove:{id}"));
            let (_, restored) = joined.split_once('|').unwrap();
            assert_eq!(
                path_points(restored, tiny_skia::Transform::identity(), None).unwrap(),
                path_points(d, tiny_skia::Transform::identity(), None).unwrap()
            );
        }
        let xml = document(r#"<g transform="translate(1 0)"><path d="M0 1H2" stroke="red"/></g>"#);
        let src = format!("svg:{}", STANDARD.encode(xml));
        let split = vector_shape(&src, 0, "place", "150,104;400,200").unwrap();
        let (id, data) = split.split_once('|').unwrap();
        assert_eq!(id, "1");
        assert!(vector_shape(data, 0, "info", "")
            .unwrap()
            .contains("L 0.5 1L 2 1"));
        assert_eq!(
            vector_shape(&src, 0, "place", "150,107;400,200").unwrap(),
            ""
        );
        assert!(vector_shape(&src, 0, "place", "150,100;0,200").is_err());
    }

    #[test]
    fn split_and_remove_line_and_curve_anchors() {
        let edit = |d: &str, op: &str| path_points(d, tiny_skia::Transform::identity(), Some(op));
        for (path, expected) in [
            ("M 0 0L 8 4", "1|M 0 0L 4 2L 8 4"),
            ("M 0 0Q 4 8 8 0", "2|M 0 0Q 2 4 4 4Q 6 4 8 0"),
            ("M 0 0C 0 8 8 8 8 0", "3|M 0 0C 0 4 2 6 4 6C 6 6 8 4 8 0"),
        ] {
            let result = edit(path, "split:0").unwrap();
            assert_eq!(result, expected);
            let (id, d) = result.split_once('|').unwrap();
            assert_eq!(
                edit(d, &format!("remove:{id}")).unwrap(),
                format!("0|{path}")
            );
            assert_eq!(edit(path, "split:1").unwrap(), expected);
        }
        let multi = "M0 0L8 0L8 8ZM10 10L20 10L20 20";
        let closed = edit(multi, "split:2").unwrap();
        assert_eq!(closed, "3|M 0 0L 8 0L 8 8L 4 4ZM 10 10L 20 10L 20 20");
        assert_eq!(
            edit(multi, "remove:3").unwrap(),
            "3|M 0 0L 8 0L 8 8ZM 20 10L 20 20"
        );
        assert_eq!(
            edit(multi, "remove:5").unwrap(),
            "4|M 0 0L 8 0L 8 8ZM 10 10L 20 10"
        );
        assert!(edit(multi, "remove:2").is_err());
        assert!(edit("M0 0L8 8", "remove:1").is_err());
        assert!(edit("M0 0Q4 8 8 0L9 9", "remove:1").is_err());
        assert!(edit(multi, "split:100").is_err());
        assert_eq!(
            edit("M0 0L1 1L2 2M5 5L6 6", "remove:1").unwrap(),
            "0|M 0 0L 2 2M 5 5L 6 6"
        );
    }

    #[test]
    fn handles_follow_transforms_and_anchors() {
        let xml = document(r#"<g transform="scale(2)"><path d="M0 0c0 1 1 1 1 0q0 1 1 1Z"/></g>"#);
        let src = format!("svg:{}", STANDARD.encode(xml));
        assert_eq!(
            vector_shape(&src, 0, "points", "").unwrap(),
            "0,0,-1,-1|0,2,0,-1|2,2,3,-1|2,0,-1,-1|2,2,3,5|4,2,-1,-1"
        );
        let changed = vector_shape(&src, 0, "point", "3,1,0").unwrap();
        assert_eq!(
            vector_shape(&changed, 0, "points", "").unwrap(),
            "0,0,-1,-1|0,2,0,-1|3,2,3,-1|3,0,-1,-1|3,2,3,5|4,2,-1,-1"
        );
        let single = vector_shape(&changed, 0, "point", "2,0,-1").unwrap();
        assert!(vector_shape(&single, 0, "points", "")
            .unwrap()
            .contains("|3,1,3,-1|3,0,-1,-1|3,2,3,5|"));
        assert!(vector_shape(&src, 0, "point", "6,1,0").is_err());
        assert!(vector_shape(&src, 0, "point", "0,NaN,1").is_err());
        assert_eq!(
            path_points(
                "M1 1h2v2ZM6 6l1 1",
                tiny_skia::Transform::identity(),
                Some("1,0,1")
            )
            .unwrap(),
            "M 1 1L 3 2L 3 3ZM 6 6L 7 7"
        );
    }

    #[test]
    fn scalable_and_cropped() {
        let xml = document(
            r##"<rect width="2" height="2" fill="#ff0000"/><rect x="2" width="2" height="2" fill="#0000ff"/>"##,
        );
        let data = STANDARD.encode(xml);
        let fit = render(&data, Some((8, 8, 0))).unwrap();
        assert_eq!(fit.pixels[0], 0);
        assert_eq!(fit.pixels[16], 0xffff0000);
        assert_eq!(fit.pixels[23], 0xff0000ff);
        let crop = render(&format!("{data}:2,0,2,2"), Some((16, 8, 0))).unwrap();
        assert_eq!(crop.pixels[0], 0);
        assert_eq!(crop.pixels[4], 0xff0000ff);
        assert_eq!(crop.pixels[11], 0xff0000ff);
        assert_eq!(crop.pixels[12], 0);
        assert!(render(&format!("{data}:2,0,3,2"), Some((16, 8, 0))).is_err());
        assert!(render(&format!("{data}:2,0,2,2"), None).is_err());
        let diagonal = STANDARD.encode(document(r#"<path d="M0 0L4 2H0Z"/>"#));
        let scaled = render(&diagonal, Some((400, 200, 2))).unwrap();
        assert_eq!(scaled.pixels[100 * 400 + 150], 0xff000000);
        assert_eq!(scaled.pixels[100 * 400 + 250], 0);
    }

    #[test]
    fn rejects_external_content_and_oversized_sources() {
        for body in [
            r#"<image href="file.png"/>"#,
            "<script/>",
            "<text>Live text</text>",
            r#"<rect width="4" height="2" onclick="foo()"/>"#,
            "<foreignObject/>",
            r#"<rect width="4" height="2" fill="url(other.svg)"/>"#,
        ] {
            assert!(parse(document(body).as_bytes()).is_err());
        }
        let shape = document(r#"<circle cx="1" cy="1" r="1"/>"#);
        assert!(parse(shape.replace("width=\"4\"", "width=\"1800\"").as_bytes()).is_err());
        assert!(parse(&vec![b' '; LIMIT + 1]).is_err());
        assert!(
            parse(format!("<!DOCTYPE svg [<!ENTITY name 'test'>]>{shape}").as_bytes()).is_err()
        );
    }
}
