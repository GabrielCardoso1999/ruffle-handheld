//! Produce a semantic-control fixture with renamed classes and relocated layout.
//! The original and modified traces must match before using it as a native test.
use swf::avm2::{read::Reader, types as abc, write::Writer};
use swf::extensions::ReadSwfExt;
fn relocate(body: &mut abc::MethodBody, params: usize) -> bool {
    if body.num_locals > 128 {
        return false;
    }
    let map = |v: &mut u32| {
        if *v > params as u32 && *v < body.num_locals {
            *v = params as u32 + body.num_locals - *v;
        }
    };
    let mut reader = Reader::new(&body.code);
    let mut code = Vec::new();
    while !reader.as_slice().is_empty() {
        let before = reader.as_slice().len();
        let Ok(mut op) = reader.read_op() else {
            return false;
        };
        let old_len = before - reader.as_slice().len();
        match &mut op {
            abc::Op::GetLocal { index }
            | abc::Op::SetLocal { index }
            | abc::Op::Kill { index }
            | abc::Op::IncLocal { index }
            | abc::Op::IncLocalI { index }
            | abc::Op::DecLocal { index }
            | abc::Op::DecLocalI { index } => map(index),
            abc::Op::HasNext2 {
                object_register,
                index_register,
            } => {
                map(object_register);
                map(index_register);
            }
            _ => {}
        }
        let start = code.len();
        Writer::new(&mut code).write_op(&op).unwrap();
        if code.len() - start != old_len {
            return false;
        }
    }
    if code.len() != body.code.len() {
        return false;
    }
    body.code = code;
    true
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let data = std::fs::read(&args[1]).unwrap();
    let buf = swf::decompress_swf(&data[..]).unwrap();
    let movie = swf::parse_swf(&buf).unwrap();
    let mut rewritten = Vec::new();
    let (mut names, mut locals, mut fields, mut methods) = (0, 0, 0, 0);
    for tag in &movie.tags {
        let data = match tag {
            swf::Tag::DoAbc(d) => *d,
            swf::Tag::DoAbc2(t) => t.data,
            _ => continue,
        };
        let mut abc = Reader::new(data).read().unwrap();
        for body in &mut abc.method_bodies {
            let params = abc.methods[body.method.0 as usize].params.len();
            locals += usize::from(relocate(body, params));
        }
        for class in &mut abc.instances {
            let abc::Multiname::QName { name, .. } =
                abc.constant_pool.multinames[class.name.0 as usize - 1]
            else {
                continue;
            };
            if abc.constant_pool.strings[name.0 as usize - 1] != b"b2Vec2" {
                continue;
            }
            let slots: Vec<_> = class
                .traits
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    matches!(
                        t.kind,
                        abc::TraitKind::Slot { .. } | abc::TraitKind::Const { .. }
                    )
                    .then_some(i)
                })
                .collect();
            if slots.len() == 2 {
                class.traits.swap(slots[0], slots[1]);
                fields += 2;
            }
            for t in &mut class.traits {
                match &mut t.kind {
                    abc::TraitKind::Slot { slot_id, .. }
                    | abc::TraitKind::Const { slot_id, .. } => {
                        if *slot_id == 1 || *slot_id == 2 {
                            *slot_id = 3 - *slot_id;
                            fields += 1;
                        }
                    }
                    _ => {}
                }
            }
            let ids: Vec<_> = class
                .traits
                .iter()
                .enumerate()
                .filter_map(|(i, t)| matches!(t.kind, abc::TraitKind::Method { .. }).then_some(i))
                .collect();
            let mut values: Vec<_> = ids.iter().map(|&i| class.traits[i].clone()).collect();
            values.reverse();
            for (&i, mut t) in ids.iter().zip(values) {
                if let abc::TraitKind::Method { disp_id, .. } = &mut t.kind {
                    *disp_id = 0;
                }
                class.traits[i] = t;
                methods += 1;
            }
        }
        for s in &mut abc.constant_pool.strings {
            if s.windows(6).any(|w| w == b"Box2D.") {
                *s = String::from_utf8_lossy(s)
                    .replace("Box2D.", "VerifiedPhysics.")
                    .into_bytes();
                names += 1;
            }
        }
        let mut output = Vec::new();
        Writer::new(&mut output).write(abc).unwrap();
        rewritten.push(output);
    }
    let mut i = 0;
    let tags: Vec<_> = movie
        .tags
        .into_iter()
        .map(|t| match t {
            swf::Tag::DoAbc(_) => {
                let d = &rewritten[i];
                i += 1;
                swf::Tag::DoAbc(d)
            }
            swf::Tag::DoAbc2(t) => {
                let d = &rewritten[i];
                i += 1;
                swf::Tag::DoAbc2(swf::DoAbc2 { data: d, ..t })
            }
            t => t,
        })
        .collect();
    swf::write_swf(
        movie.header.swf_header(),
        &tags,
        std::fs::File::create(&args[2]).unwrap(),
    )
    .unwrap();
    eprintln!("renamed={names} register_methods={locals} fields={fields} methods={methods}");
    assert!(names > 0 && locals > 0 && fields > 0 && methods > 0);
}
