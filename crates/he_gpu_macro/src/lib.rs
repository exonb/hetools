//! `#[he_gpu::kernel]`: a function in the kernel subset (see he_gpu's DESIGN.md) becomes
//! - `__item`: the work of one item as plain Rust (the CPU target), generated from the parse, not copied;
//! - the SPIR-V module of the same parse (the GPU target), checked at compile time;
//! - a host function of the kernel's name: rags as `&[impl AsRef<[T]>]`, columns / tables as slices, uniforms by value, the
//!   outputs returned in parameter order (an `Out` one value per item, a `Put` the items' elements back to back; a tuple
//!   for several), run through `he_gpu::Launch`.
//!
//! Attribute (host Rust expressions over one item's parameters): `cost = ..` (work of an item, default 1), `order = ..`
//! (items sorted by it, largest first, before packing), `max = ..` (an item costing more stays on the CPU), `min = ..` (a call
//! costing less in total stays on the CPU), `cpu = path` (a faster CPU version of one item: the kernel's arguments without
//! scratch, puts as `&mut [T]`, returning the `Out`s as a tuple; it must compute the same).
//! `tol = ..` (one constant, or `[..]` with one per `Out` / `Put` in parameter order): how far a result of the device may be from
//! the CPU's, relative to max(1, |value|), when he_gpu compares some of them (default: exact 0, fast 1e-9 for f64, 1e-5 for f32).
//! `math = fast`: on the device f64 is a pair of f32 and `/`, `sqrt` are its own instructions (pair.rs); the CPU keeps f64.

mod ast;
mod check;
mod cpu;
mod op;
mod pair;
mod parse;
mod prelude;
mod spv;

use ast::*;
use proc_macro::{Span, TokenStream, TokenTree};

#[proc_macro_attribute]
pub fn kernel(attr: TokenStream, item: TokenStream) -> TokenStream {
    match build(attr, item) {
        Ok(s) => s.parse().unwrap_or_else(|e| error(&format!("he_gpu::kernel generated code does not parse: {e:?}"), Span::call_site())),
        Err(Error(m, sp)) => error(&m, sp),
    }
}

fn error(m: &str, sp: Span) -> TokenStream {
    let ts: TokenStream = format!("::core::compile_error!({m:?});").parse().unwrap();
    ts.into_iter()
        .map(|mut t| {
            t.set_span(sp);
            if let TokenTree::Group(g) = &t {
                let mut g2 = proc_macro::Group::new(g.delimiter(), g.stream().into_iter().map(|mut x| {
                    x.set_span(sp);
                    x
                }).collect());
                g2.set_span(sp);
                return TokenTree::Group(g2);
            }
            t
        })
        .collect()
}

/// `key = tokens` pairs of the attribute, the tokens as source text
fn attrs(attr: TokenStream) -> Res<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut key: Option<String> = None;
    let mut val = TokenStream::new();
    let flush = |key: &mut Option<String>, val: &mut TokenStream, out: &mut Vec<(String, String)>| {
        if let Some(k) = key.take() {
            out.push((k, std::mem::take(val).to_string()));
        }
    };
    let mut toks = attr.into_iter().peekable();
    while let Some(t) = toks.next() {
        match &t {
            TokenTree::Punct(p) if p.as_char() == ',' => flush(&mut key, &mut val, &mut out),
            TokenTree::Ident(i) if key.is_none() => {
                let k = i.to_string();
                match toks.next() {
                    Some(TokenTree::Punct(p)) if p.as_char() == '=' => {}
                    _ => return err(i.span(), "expected `name = expression`"),
                }
                if !matches!(k.as_str(), "cost" | "order" | "max" | "min" | "cpu" | "math" | "tol") {
                    return err(i.span(), "attributes: cost, order, max, min, cpu, math, tol");
                }
                key = Some(k);
            }
            _ if key.is_some() => val.extend([t.clone()]),
            _ => return err(t.span(), "expected `name = expression`"),
        }
    }
    flush(&mut key, &mut val, &mut out);
    Ok(out)
}

fn build(attr: TokenStream, item: TokenStream) -> Res<String> {
    let at = attrs(attr)?;
    let get = |k: &str| at.iter().find(|x| x.0 == k).map(|x| x.1.clone());
    let toks = parse::flatten(item);
    let mut k = parse::kernel(&toks, Span::call_site())?;
    let pre: TokenStream = prelude::SRC.parse().map_err(|_| Error("he_gpu prelude does not tokenize".into(), Span::call_site()))?;
    let mut fns = parse::helpers(&parse::flatten(pre), Span::call_site())?;
    let npre = fns.len();
    fns.append(&mut k.fns);
    k.fns = fns;
    k.fast = match get("math").as_deref().map(str::trim) {
        None | Some("exact") => false,
        Some("fast") => true,
        Some(_) => return err(Span::call_site(), "math = exact (the default: both targets give the same bits) or math = fast"),
    };
    check::kernel(&mut k)?;
    let lay = spv::layout(&k);
    // the device's kernel: with math = fast its f64 are pairs of f32; the CPU's stays as written
    let mut dev = k.clone();
    if k.fast {
        pair::lower(&mut dev, npre)?;
    }
    check::prune(&mut dev);
    let (words, i64_, f64_) = spv::module(&dev, &lay)?;
    check::prune(&mut k);
    let item_fn = cpu::item(&k);

    let ps = &k.params;
    let rags: Vec<usize> = (0..ps.len()).filter(|&i| matches!(ps[i].kind, PK::Rag)).collect();
    // host signature
    let mut gen = Vec::new();
    let mut args = Vec::new();
    for (i, p) in ps.iter().enumerate() {
        let n = &p.name;
        let t = p.ty.rust();
        match p.kind {
            PK::Rag => {
                gen.push(format!("__R{i}: ::core::convert::AsRef<[{t}]> + ::core::marker::Sync"));
                args.push(format!("{n}: &[__R{i}]"));
            }
            PK::Col => args.push(format!("{n}: &[{t}]")),
            PK::Tab => {
                gen.push(format!("__T{i}: ::he_gpu::TabSrc<{t}> + ?::core::marker::Sized"));
                args.push(format!("{n}: &__T{i}"));
            }
            PK::Acc => args.push(format!("{n}: &mut [{t}]")),
            PK::Uni => args.push(format!("{n}: {t}")),
            PK::Scr { .. } | PK::Out | PK::Put { .. } => {}
        }
    }
    let puts: Vec<usize> = (0..ps.len()).filter(|&i| matches!(ps[i].kind, PK::Put { .. })).collect();
    // returned in parameter order: an Out as one value per item, a Put as the items' elements back to back
    let rets: Vec<&Param> = ps.iter().filter(|p| matches!(p.kind, PK::Out | PK::Put { .. }) && p.name != parse::BACK).collect();
    let ret = match rets.len() {
        0 => "()".to_string(),
        1 => format!("::std::vec::Vec<{}>", rets[0].ty.rust()),
        _ => format!("({})", rets.iter().map(|p| format!("::std::vec::Vec<{}>,", p.ty.rust())).collect::<String>()),
    };
    let first = ps.iter().find(|p| matches!(p.kind, PK::Rag | PK::Col)).unwrap();
    let same_len: String = ps
        .iter()
        .filter(|p| matches!(p.kind, PK::Rag | PK::Col) && p.name != first.name)
        .map(|p| format!("::core::assert_eq!({}.len(), __n, \"he_gpu kernel `{}`: `{}` has another number of items\");\n", p.name, k.name, p.name))
        .collect();
    // one item's view, for cost / order and the CPU closure
    let view: String = ps
        .iter()
        .map(|p| match p.kind {
            PK::Rag => format!("let {0}: &[{1}] = {0}[__i].as_ref();\n", p.name, p.ty.rust()),
            PK::Col => format!("let {0}: {1} = {0}[__i];\n", p.name, p.ty.rust()),
            _ => String::new(),
        })
        .collect();
    let f = |e: Option<String>, d: &str| e.unwrap_or_else(|| d.to_string());
    let cost = f(get("cost"), "1");
    let order = get("order");
    let max = f(get("max"), "u64::MAX");
    let min = f(get("min"), "4096");

    // the CPU closure: scratch per thread, sized per item
    let scrs: Vec<usize> = (0..ps.len()).filter(|&i| matches!(ps[i].kind, PK::Scr { .. })).collect();
    let mut call_args = Vec::new();
    for (i, p) in ps.iter().enumerate() {
        match p.kind {
            PK::Rag | PK::Tab | PK::Acc => call_args.push(p.name.clone()),
            PK::Col | PK::Uni => call_args.push(p.name.clone()),
            PK::Scr { .. } => call_args.push(format!("&mut __s{i}[..__l{i}]")),
            // SAFETY: item __i's range of the put, written by this item only
            PK::Put { .. } => call_args.push(format!("unsafe {{ __pp{i}.range(__po{i}[__i], __po{i}[__i + 1]) }}")),
            PK::Out => {}
        }
    }
    // `cpu = path`: a faster CPU implementation of one item (same arguments without scratch, same result tuple)
    let cpu_over = get("cpu");
    // the kernel's own translation as device words, for the device's trial and audit (also where `cpu` is another version)
    let raw_args: Vec<String> = call_args.iter().zip((0..ps.len()).filter(|&i| !matches!(ps[i].kind, PK::Out))).map(|(a, i)| if matches!(ps[i].kind, PK::Put { .. }) { format!("&mut __rp{i}") } else { a.clone() }).collect();
    let mut raw_body = format!("__item({})", raw_args.join(", "));
    let mut cpu_body = format!("__item({})", call_args.join(", "));
    if let Some(f) = &cpu_over {
        let a: Vec<&String> = call_args.iter().filter(|a| !a.starts_with("&mut __s")).collect();
        cpu_body = format!("{f}({})", a.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
    }
    let with_scratch = |body: String, i: usize| {
        let PK::Scr { by, add } = &ps[i].kind else { unreachable!() };
        let t = ps[i].ty.rust();
        let z = cpu::zero(&ps[i].ty);
        format!(
            "{{ ::std::thread_local! {{ static __S{i}: ::core::cell::RefCell<::std::vec::Vec<{t}>> = const {{ ::core::cell::RefCell::new(::std::vec::Vec::new()) }}; }}
               __S{i}.with(|__c| {{ let mut __s{i} = __c.borrow_mut(); let __l{i} = {by}.len() + {add};
                 if __s{i}.len() < __l{i} {{ __s{i}.resize(__l{i}, {z}); }} {body} }}) }}"
        )
    };
    for &i in scrs.iter().rev() {
        raw_body = with_scratch(raw_body, i);
        if cpu_over.is_none() {
            cpu_body = with_scratch(cpu_body, i);
        }
    }
    // device results: the outputs a caller sees (not the hidden give-back word), at their words of the item's record
    let back = ps.iter().position(|p| p.name == parse::BACK);
    let host_outs: Vec<usize> = (0..ps.len()).filter(|&i| matches!(ps[i].kind, PK::Out) && Some(i) != back).collect();
    let dec: Vec<String> = host_outs.iter().map(|&i| format!("<{} as ::he_gpu::Bits>::get(&__w[{}..{}]),", ps[i].ty.rust(), lay.slot[i], lay.slot[i] + ps[i].ty.words())).collect();
    let vs: Vec<String> = (0..host_outs.len()).map(|j| format!("__v{j}")).collect();
    let mut result = format!(
        "{} for __x in __r {{ {} }}",
        vs.iter().map(|v| format!("let mut {v} = ::std::vec::Vec::with_capacity(__n);")).collect::<String>(),
        (0..host_outs.len()).map(|j| format!("__v{j}.push(__x.{j});")).collect::<String>()
    );
    let mut names = Vec::new();
    let mut j = 0;
    for (i, p) in ps.iter().enumerate() {
        match p.kind {
            PK::Out if Some(i) != back => {
                names.push(format!("__v{j}"));
                j += 1;
            }
            PK::Put { .. } => names.push(format!("__pv{i}")),
            _ => {}
        }
    }
    result += &match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        _ => format!("({})", names.iter().map(|v| format!("{v},")).collect::<String>()),
    };
    let launch_args: Vec<String> = ps
        .iter()
        .enumerate()
        .filter_map(|(i, p)| match p.kind {
            PK::Rag => Some(format!("::he_gpu::Arg::Rag(&::he_gpu::Rags::<{1}, _>({0}, ::core::marker::PhantomData))", p.name, p.ty.rust())),
            PK::Col => Some(format!("::he_gpu::Arg::Col(&::he_gpu::Cols({0}))", p.name)),
            PK::Uni => Some(format!("::he_gpu::Arg::Uni(::he_gpu::Bits::words(&{0}))", p.name)),
            PK::Tab => Some(format!("::he_gpu::Arg::Tab(::he_gpu::bytes({0}), {0}.len(), __id_{0})", p.name)),
            PK::Acc => Some(format!("::he_gpu::Arg::Acc({0})", p.name)),
            PK::Put { .. } => Some(format!("::he_gpu::Arg::Put(&__pl{i})")),
            _ => None,
        })
        .collect();
    let rag_defs: Vec<String> = rags.iter().map(|&i| format!("({}, {})", lay.slot[i], ps[i].ty.elem_bytes())).collect();
    let col_defs: Vec<String> = ps.iter().enumerate().filter(|(_, p)| matches!(p.kind, PK::Col)).map(|(i, p)| format!("({}, {})", lay.slot[i], p.ty.words())).collect();
    let scr_defs: Vec<String> = scrs
        .iter()
        .map(|&i| {
            let PK::Scr { by, add } = &ps[i].kind else { unreachable!() };
            let r = rags.iter().position(|&j| ps[j].name == *by).unwrap();
            format!("({r}, {add}, {})", ps[i].ty.words())
        })
        .collect();
    let prologue: String = ps
        .iter()
        .map(|p| match p.kind {
            PK::Tab => format!(
                "let __id_{0} = ::he_gpu::TabSrc::resident({0}); let {0}: &[{1}] = ::he_gpu::TabSrc::slice({0});\n",
                p.name,
                p.ty.rust()
            ),
            PK::Acc => format!("let {0}: &[::core::sync::atomic::AtomicU32] = ::he_gpu::atomic_words({0});\n", p.name),
            _ => String::new(),
        })
        .collect();
    let put_defs: Vec<String> = puts.iter().map(|&i| format!("({}, {})", lay.slot[i], ps[i].ty.words())).collect();
    // per put: its length per item; the plain function also allocates the output and copies device words into it
    let mut put_lens = String::new();
    let mut put_out = String::new();
    let mut put_fin = String::new();
    for (pi, &i) in puts.iter().enumerate() {
        let PK::Put { len } = &ps[i].kind else { unreachable!() };
        let t = ps[i].ty.rust();
        put_lens += &format!(
            "#[allow(unused_variables, clippy::all)]
             let __pl{i} = |__i: usize| -> usize {{ {view} ({len}) as usize }};\n"
        );
        put_out += &format!(
            "let __po{i}: ::std::vec::Vec<usize> = ::core::iter::once(0).chain((0..__n).scan(0usize, |__s, __i| {{ *__s += __pl{i}(__i); ::core::option::Option::Some(*__s) }})).collect();
             let mut __pv{i}: ::std::vec::Vec<{t}> = ::std::vec![{z}; __po{i}[__n]];
             let __pp{i} = ::he_gpu::PutPtr(__pv{i}.as_mut_ptr());\n",
            z = cpu::zero(&ps[i].ty)
        );
        // SAFETY: item __i's range, as in the CPU closure
        put_fin += &format!(
            "{{ let __o = unsafe {{ __pp{i}.range(__po{i}[__i], __po{i}[__i + 1]) }};
               for (__e, __c) in __o.iter_mut().zip(__g.put({pi}).chunks_exact({w})) {{ *__e = <{t} as ::he_gpu::Bits>::get(__c); }} }}\n",
            w = ps[i].ty.words()
        );
    }
    let spirv: String = words.iter().map(|w| format!("{w:#x},")).collect();
    let order_arg = match &order {
        Some(_) => "::core::option::Option::Some(&__order)".to_string(),
        None => "::core::option::Option::None".to_string(),
    };
    let order_fn = order.map_or(String::new(), |o| format!("let __order = |__i: usize| -> u64 {{ {view} ({o}) as u64 }};"));
    let kdef = format!("__HE_GPU_{}", k.name.to_uppercase());
    let back_word = back.map_or("u32::MAX".to_string(), |i| lay.slot[i].to_string());
    // the audit's view of the results: per output / put its words and tolerance
    let tol = get("tol");
    let list = tol.as_ref().is_some_and(|t| t.trim_start().starts_with('['));
    let mut n_val = 0;
    let mut val = |p: &Param| {
        let mut e = &p.ty;
        while let Ty::Arr(t, _) = e {
            e = t;
        }
        let (word, d) = match e {
            Ty::F32 => ("F32", if k.fast { "1e-5" } else { "0.0" }),
            Ty::F64 => ("F64", if k.fast { "1e-9" } else { "0.0" }),
            _ => ("Bits", "0.0"),
        };
        let tol = match &tol {
            _ if p.name == parse::BACK => "0.0".to_string(),
            Some(t) if list => format!("{t}[{n_val}]"),
            Some(t) if word != "Bits" => t.clone(),
            _ => d.to_string(),
        };
        n_val += (p.name != parse::BACK) as usize;
        format!("::he_gpu::Val {{ words: {}, word: ::he_gpu::Word::{word}, tol: {tol} }}", p.ty.words())
    };
    let (mut out_vals, mut put_vals) = (Vec::new(), Vec::new());
    for (i, p) in ps.iter().enumerate() {
        match p.kind {
            PK::Out => out_vals.push(format!("({}, {})", lay.slot[i], val(p))),
            PK::Put { .. } => put_vals.push(val(p)),
            _ => {}
        }
    }
    let tol_check = if list { format!("const _: [f64; {}] = {};\n", rets.len(), tol.clone().unwrap_or_default()) } else { String::new() };
    let mut raw = String::new();
    for (j, p) in ps.iter().filter(|p| matches!(p.kind, PK::Acc)).enumerate() {
        raw += &format!("let {}: &[::core::sync::atomic::AtomicU32] = &__ac[{j}];\n", p.name);
    }
    for &i in &puts {
        raw += &format!("let mut __rp{i}: ::std::vec::Vec<{}> = ::std::vec![{}; __pl{i}(__i)];\n", ps[i].ty.rust(), cpu::zero(&ps[i].ty));
    }
    raw += &format!("let __ro = {raw_body};\n");
    for (j, i) in (0..ps.len()).filter(|&i| matches!(ps[i].kind, PK::Out)).enumerate() {
        raw += &format!("::he_gpu::Bits::put(&__ro.{j}, &mut __ow[{}..{}]);\n", lay.slot[i], lay.slot[i] + ps[i].ty.words());
    }
    for &i in &puts {
        raw += &format!("for __e in &__rp{i} {{ __pw.extend(::he_gpu::Bits::words(__e)); }}\n");
    }
    // shared by both host functions: the kernel, its arguments, cost / order / put lengths
    let common = format!(
        "{prologue}
    let __n = {first}.len();
    {same_len}
    {put_lens}
    #[allow(unused_variables, clippy::all)]
    let __cost = |__i: usize| -> u64 {{ {view} ({cost}) as u64 }};
    #[allow(unused_variables, clippy::all)]
    {order_fn}
    {item_fn}
    #[allow(unused_variables, unused_mut, clippy::all)]
    let __raw = |__i: usize, __ac: &[::std::vec::Vec<::core::sync::atomic::AtomicU32>], __ow: &mut [u32], __pw: &mut ::std::vec::Vec<u32>| {{ {view} {raw} }};
    let __launch = ::he_gpu::Launch {{
        kernel: &{kdef}, n: __n, args: &[{launch_args}], cost: &__cost, order: {order_arg}, max: ({max}) as u64, min: ({min}) as u64, raw: &__raw,
    }};",
        first = first.name,
        launch_args = launch_args.join(", "),
    );
    let mut out = format!(
        r#"
#[allow(non_upper_case_globals)]
{tol_check}static {kdef}: ::he_gpu::KernelDef = ::he_gpu::KernelDef {{
    name: "{name}", spirv: &[{spirv}], rec: {rec}, uni_words: {uni}, out_words: {outw}, n_tab: {ntab}, n_acc: {nacc},
    rags: &[{rag_defs}], cols: &[{col_defs}], scrs: &[{scr_defs}], puts: &[{put_defs}], int64: {i64_}, float64: {f64_}, back: {back_word},
    outs: &[{out_vals}], put_vals: &[{put_vals}],
}};
"#,
        name = k.name,
        rec = lay.rec,
        uni = lay.uni_words,
        outw = lay.out_words,
        ntab = lay.n_tab,
        nacc = lay.n_acc,
        rag_defs = rag_defs.join(", "),
        col_defs = col_defs.join(", "),
        scr_defs = scr_defs.join(", "),
        put_defs = put_defs.join(", "),
        out_vals = out_vals.join(", "),
        put_vals = put_vals.join(", "),
    );
    // the plain host function: not for a kernel that gives back without a CPU version (its own CPU target would give back too)
    if back.is_none() || cpu_over.is_some() {
        out += &format!(
            r#"
{vis} fn {name}<{gen}>({args}) -> {ret} {{
    {common}
    {put_out}
    #[allow(unused_variables, clippy::all)]
    let __cpu = |__i: usize| {{ {view} {cpu_body} }};
    #[allow(unused_variables, clippy::all)]
    let __fin = |__i: usize, __g: &::he_gpu::Got| {{ {put_fin} let __w = __g.out(); ({dec}) }};
    let __r = __launch.share(&__cpu, &__fin);
    {result}
}}
"#,
            vis = k.vis,
            name = k.name,
            gen = gen.join(", "),
            args = args.join(", "),
            dec = dec.concat(),
        );
    }
    // `NAME_with`: the caller's CPU path and finish (outputs by value, puts as device-memory slices)
    let mut fin_tys = Vec::new();
    let mut fin_args = Vec::new();
    for (i, p) in ps.iter().enumerate() {
        match p.kind {
            PK::Out if Some(i) != back => {
                fin_tys.push(p.ty.rust());
                fin_args.push(format!("<{} as ::he_gpu::Bits>::get(&__w[{}..{}])", p.ty.rust(), lay.slot[i], lay.slot[i] + p.ty.words()));
            }
            PK::Put { .. } => {
                if !view32(&p.ty) {
                    return err(p.sp, "a `Put` of NAME_with is a slice of device words: element types u32 / i32 / f32 (or arrays of them)");
                }
                let pi = puts.iter().position(|&x| x == i).unwrap();
                fin_tys.push(format!("&[{}]", p.ty.rust()));
                fin_args.push(format!("::he_gpu::view::<{}>(__g.put({pi}))", p.ty.rust()));
            }
            _ => {}
        }
    }
    let gen_with = gen.iter().map(|g| format!("{g}, ")).collect::<String>();
    out += &format!(
        r#"
#[allow(clippy::too_many_arguments)]
{vis} fn {name}_with<{gen_with}__O: ::core::marker::Send>({args}, cpu: impl Fn(usize) -> __O + ::core::marker::Sync, fin: impl Fn(usize, {fin_tys}) -> __O + ::core::marker::Sync) -> ::std::vec::Vec<__O> {{
    {common}
    let __fin = |__i: usize, __g: &::he_gpu::Got| {{ let __w = __g.out(); fin(__i, {fin_args}) }};
    __launch.share(&cpu, &__fin)
}}
"#,
        vis = k.vis,
        name = k.name,
        args = args.join(", "),
        fin_tys = fin_tys.join(", "),
        fin_args = fin_args.join(", "),
    );
    Ok(out)
}

/// element types whose device words are the values themselves (a put viewed in place)
fn view32(t: &Ty) -> bool {
    match t {
        Ty::U32 | Ty::I32 | Ty::F32 => true,
        Ty::Arr(e, _) => view32(e),
        _ => false,
    }
}
