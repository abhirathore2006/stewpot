//! `api.ts`: a class with typed functions for each group of methods.

use std::fmt::Write;

use anyhow::Result;

use super::api::{self, alone, camel, Func, LEFT_OUT};
use super::ts::{jsdoc, lit};
use super::{Field, Model};

/// One function. `on_session` leaves the session out, which the class fills in.
fn function(out: &mut String, m: &Model, f: &Func, on_session: bool) {
    let fields: Vec<Field> = if on_session { f.without_session() } else { f.fields.clone() };
    let method = lit(&f.method.name);
    jsdoc(out, &Some(f.words().join("\n")), "  ");
    let given = format!("Methods[{method}][\"params\"]");
    let ty = if on_session { format!("Omit<{given}, \"session_id\">") } else { given };
    let one = alone(m, &fields);
    let args = match one {
        _ if fields.is_empty() && !f.key => String::new(),
        Some(_) => format!("params: {ty} | string"),
        None if fields.iter().any(|f| f.required) => format!("params: {ty}"),
        None => format!("params: {ty} = {{}}"),
    };
    let params = match one {
        // A text is a type of its own for some, such as a mode.
        Some(f) => format!("(typeof params === \"string\" ? {{ {}: params }} : params)", f.name),
        None if args.is_empty() => "{}".into(),
        None => "params".into(),
    };
    let params = if on_session && args.is_empty() { "{ session_id: this.id }".into() } else if on_session { format!("{{ ...{params}, session_id: this.id }}") } else { params };
    let params = if one.is_some() { format!("{params} as Methods[{method}][\"params\"]") } else { params };
    let (result, call) = match f.void() {
        true => ("void", format!("await this.client.request({method}, {params});")),
        false => (f.method.result.as_str(), format!("return this.client.request({method}, {params});")),
    };
    let _ = writeln!(out, "  async {}({args}): Promise<{result}> {{\n    {call}\n  }}\n", camel(&f.name));
}

pub fn render(m: &Model) -> Result<String> {
    let all = api::functions(m)?;
    let groups = api::groups(&all);
    let mut body = String::new();
    for (group, list) in &groups {
        let name = api::type_name(group);
        // `client.sessions` gets the functions that return a session by hand, in client.ts.
        let class = if *group == "sessions" { "SessionsBase".to_owned() } else { name.clone() };
        let _ = writeln!(body, "/** `client.{}` */\nexport class {class} {{\n  constructor(protected readonly client: Caller) {{}}\n", camel(group));
        for f in list.iter().filter(|f| !f.by_hand_on_client()) {
            function(&mut body, m, f, false);
        }
        body.truncate(body.trim_end().len());
        body.push_str("\n}\n\n");
        let own: Vec<_> = list.iter().filter(|f| f.on_session && *group != "sessions").collect();
        if !own.is_empty() {
            let _ = writeln!(body, "/** `session.{}` */\nexport class Session{name} {{\n  constructor(\n    private readonly client: Caller,\n    private readonly id: string,\n  ) {{}}\n", camel(group));
            for f in own {
                function(&mut body, m, f, true);
            }
            body.truncate(body.trim_end().len());
            body.push_str("\n}\n\n");
        }
    }

    body.push_str("/** The groups of a client. */\nexport abstract class ClientApi implements Caller {\n");
    for (group, _) in groups.iter().filter(|(g, _)| *g != "sessions") {
        let _ = writeln!(body, "  readonly {}: {} = new {}(this);", camel(group), api::type_name(group), api::type_name(group));
    }
    body.push_str("\n  /** Call a method by its name. */\n  abstract request<M extends MethodName>(method: M, ...args: ParamsArgs<M>): Promise<Methods[M][\"result\"]>;\n}\n\n");

    body.push_str("/** What a session can do, besides what `Session` adds. */\nexport abstract class SessionApi {\n");
    let with: Vec<_> = groups.iter().filter(|(g, l)| *g != "sessions" && l.iter().any(|f| f.on_session)).collect();
    for (group, _) in &with {
        let _ = writeln!(body, "  readonly {}: Session{};", camel(group), api::type_name(group));
    }
    body.push_str("\n  constructor(\n    protected readonly client: Caller,\n    readonly id: string,\n  ) {\n");
    for (group, _) in &with {
        let _ = writeln!(body, "    this.{} = new Session{}(client, id);", camel(group), api::type_name(group));
    }
    body.push_str("  }\n\n");
    for f in all.iter().filter(|f| f.group == "sessions" && f.on_session && !f.by_hand_on_session()) {
        function(&mut body, m, f, true);
    }
    body.truncate(body.trim_end().len());
    body.push_str("\n}\n\n");

    body.push_str("/** The function of each method: on a client, and on a session for those that need one. */\n");
    body.push_str("export const FUNCTIONS: Readonly<Record<string, { client: string; session?: string }>> = {\n");
    for f in &all {
        let session = if f.on_session { format!(", session: {}", lit(&f.path(true, camel))) } else { String::new() };
        let _ = writeln!(body, "  {}: {{ client: {}{session} }},", lit(&f.method.name), lit(&f.path(false, camel)));
    }
    body.push_str("};\n\n/** Methods without a function of their own, and what does their work. */\nexport const LEFT_OUT: Readonly<Record<string, string>> = {\n");
    for (n, why) in LEFT_OUT {
        let _ = writeln!(body, "  {}: {},", lit(n), lit(why));
    }
    body.push_str("};\n");

    let mut names: Vec<&str> = all.iter().filter(|f| !f.void() && body.contains(&format!("Promise<{}>", f.method.result))).map(|f| f.method.result.as_str()).chain(["MethodName", "Methods"]).collect();
    names.sort();
    names.dedup();
    let mut out = String::from("// Generated by `cargo xtask sdk` from schema/stewpot.schema.json. Do not edit.\n/* eslint-disable */\n\nimport type {\n");
    for n in names {
        let _ = writeln!(out, "  {n},");
    }
    out.push_str("} from \"./generated.js\";\n\n");
    out.push_str("/** Arguments of `request(method, ...)`: params may be omitted when every field is optional. */\n");
    out.push_str("export type ParamsArgs<M extends MethodName> = {} extends Methods[M][\"params\"] ? [params?: Methods[M][\"params\"]] : [params: Methods[M][\"params\"]];\n\n");
    out.push_str("/** Something that can call methods. */\nexport interface Caller {\n  request<M extends MethodName>(method: M, ...args: ParamsArgs<M>): Promise<Methods[M][\"result\"]>;\n}\n\n");
    Ok(out + &body)
}
