//! Generate the API types from the vendored OpenAPI document.
//!
//! progenitor supplies the types (through typify); the client is hand-written in `src/`.
//!
//! Ubiquiti publishes the document at `https://developer.ui.com/network/v<version>/openapi.json`.
//! It is checked in unmodified under `specs/`; the adjustments below are applied in memory, at
//! build time, so the diff against upstream is always visible and a new version is a one-file
//! swap. Each adjustment is lossless for the API surface:
//!
//! 1. `openapi: 3.1.0` becomes `3.0.3`. The document uses no 3.1-only constructs (no type arrays,
//!    `const`, or `nullable`), and progenitor accepts 3.0 only.
//! 2. `info.license: {}` is dropped: 3.0 requires a license `name`.
//! 3. Schemas that describe a type hierarchy (`discriminator.mapping` on a base schema whose
//!    subtypes use `allOf: [{$ref: base}, {...}]`) become plain tagged unions (`oneOf` over the
//!    subtypes, each with the base's properties inlined and the discriminator property pinned to
//!    its single value). progenitor's type generator handles `oneOf`; the inheritance form would
//!    otherwise collapse into untyped JSON.
//! 4. Numeric fields whose `default`, `example` or `enum` values are quoted strings are coerced.
//! 5. Schema names containing spaces or punctuation (`"Create or update Network"`) are rewritten
//!    to identifiers so the generated Rust names are predictable.
//! 6. For each writable object (networks, WiFi broadcasts, firewall zones, policies and their
//!    ordering, DNS policies, ACL rules, traffic matching lists) a second copy of the
//!    create/update schema tree is added under a `Spec` prefix. In the copy, every field that
//!    holds the id of another writable object (`networkIds`, `zoneId`, `trafficMatchingListId`,
//!    `orderedFirewallPolicyIds`, …) becomes optional and gains a sibling `…Ref`/`…Refs` field
//!    naming a Kubernetes resource instead, and every string field that holds a secret (WiFi
//!    passphrases, pre-shared keys, RADIUS and other shared secrets) becomes optional and gains
//!    a sibling `…SecretRef` field naming a key in a Kubernetes Secret. These `Spec*` types are
//!    what the operator's custom resources carry; the operator resolves the references, reads
//!    the Secrets and converts to the API type. A list that gained a `…Refs` sibling is
//!    serialized even when empty, so the API type, which still requires it, converts.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write,
    fs,
    path::Path,
};

use heck::{ToSnakeCase, ToUpperCamelCase};
use openapiv3::{
    Content, IntegerFormat, MediaType, OpenAPI, Parameter, ParameterData, ParameterSchemaOrContent,
    ReferenceOr, Schema, SchemaKind, StatusCode, Type, VariantOrUnknownOrEmpty,
};
use progenitor::{GenerationSettings, Generator, InterfaceStyle, TagStyle, TypeImpl};
use schemars08::schema::SchemaObject;
use serde_json::{Map, Value, json};

const SPEC: &str = "specs/network-v11.1.61.json";

fn main() {
    println!("cargo:rerun-if-changed={SPEC}");
    println!("cargo:rerun-if-changed=build.rs");

    let raw = fs::read_to_string(SPEC).expect("read vendored OpenAPI document");
    let mut doc: Value = serde_json::from_str(&raw).expect("parse OpenAPI document");
    let secret_shapes = normalize(&mut doc);

    let spec: OpenAPI =
        serde_json::from_value(doc).expect("normalized document is valid OpenAPI 3.0");

    let mut settings = GenerationSettings::new();
    settings
        .with_interface(InterfaceStyle::Builder)
        .with_tag(TagStyle::Merged);
    // Every secret-valued string property was given `format: password` by `normalize`; each
    // distinct shape of such a property becomes `Secret` instead of a `String` or a validating
    // newtype. typify matches a conversion on the whole schema (less title and description), so
    // only the marked properties are affected.
    for shape in secret_shapes {
        let schema: SchemaObject =
            serde_json::from_str(&shape).expect("secret property shape is a schema");
        settings.with_conversion(
            schema,
            "crate::redact::Secret",
            std::iter::empty::<TypeImpl>(),
        );
    }
    let generator = Generator::build(&settings, &spec).expect("build generator");
    // The typespace renders as a bare module body. It is wrapped in `mod types` before
    // formatting so prettyplease wraps lines at the width they have inside the module, and so
    // the output is the very text progenitor's own client generator embeds.
    let body = generator.typespace().to_codespace().into_stream();
    // One struct per operation, in a sibling module. Its derives carry no `::serde::` prefix
    // and it has no `Spec…` struct, so the two textual passes below leave it alone.
    let ops = operations(&spec, &operation_order(&spec), &generator);
    let tokens = format!(
        "/// Types generated from the vendored OpenAPI document.\n\
         #[allow(clippy::all, clippy::pedantic, rustdoc::all, unused_imports, dead_code)]\n\
         pub mod types {{ {body} }}\n\
         /// One struct per operation of the vendored OpenAPI document, each implementing\n\
         /// [`Operation`](crate::Operation).\n\
         #[allow(clippy::all, clippy::pedantic, rustdoc::all)]\n\
         pub mod op {{\n\
         use ::uuid::Uuid;\n\
         use ::reqwest::Method;\n\
         use crate::{{types, operation::{{Decode, Encode, Operation, Paged}}}};\n\
         {ops}\n\
         }}"
    );
    let ast = syn::parse_str(&tokens).expect("generated code parses");
    let content = keep_referenced_lists(&add_schema_derive(&prettyplease::unparse(&ast)));

    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("codegen.rs");
    fs::write(out, content).expect("write generated types");
}

/// Give every generated type a `schemars::JsonSchema` derive behind the `schemars` feature, so
/// the types can sit inside Kubernetes custom resource schemas. progenitor 0.17 offers no hook
/// for extra derives, hence the textual rewrite of its fixed derive list.
fn add_schema_derive(code: &str) -> String {
    const ATTR: &str = "#[cfg_attr(feature = \"schemars\", derive(::schemars::JsonSchema))]\n";
    let mut out = String::with_capacity(code.len() + code.len() / 20);
    let mut lines = code.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        // Every generated data type carries a derive list that starts with a serde trait, on
        // one line or, when long, on the next; builder and client types carry plain
        // `Clone, Debug` and need no schema.
        let serde_derive = trimmed.starts_with("#[derive(::serde::")
            || (trimmed == "#[derive(\n"
                && lines
                    .peek()
                    .is_some_and(|next| next.trim_start().starts_with("::serde::")));
        if serde_derive {
            out.push_str(&line[..line.len() - trimmed.len()]);
            out.push_str(ATTR);
        }
        out.push_str(line);
    }
    out
}

/// In the `Spec…` twins a list that gained a `…Refs` sibling is no longer required, so a
/// resource may fill it by references alone; typify renders such a list with
/// `skip_serializing_if = Vec::is_empty`. The operator converts a spec by serializing it and
/// deserializing the API type, which still requires the list, so an empty list has to be
/// written. This drops the skip from every list a `…Refs` field feeds.
fn keep_referenced_lists(code: &str) -> String {
    const SKIP: &str = "skip_serializing_if = \"::std::vec::Vec::is_empty\"";
    const STRUCT: &str = "\n    pub struct Spec";
    const END: &str = "\n    }\n";
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    let mut kept = 0;
    while let Some(at) = rest.find(STRUCT) {
        let start = at + 1;
        let line_end = start + rest[start..].find('\n').expect("line ends");
        if !rest[start..line_end].ends_with('{') {
            out.push_str(&rest[..line_end]);
            rest = &rest[line_end..];
            continue;
        }
        let end = line_end + rest[line_end..].find(END).expect("struct block closes") + END.len();
        out.push_str(&rest[..start]);
        out.push_str(&keep_lists_in(&rest[start..end], SKIP, &mut kept));
        rest = &rest[end..];
    }
    out.push_str(rest);
    assert!(
        kept > 0,
        "no referenced list found: has the generated layout changed?"
    );
    out
}

fn keep_lists_in(block: &str, skip: &str, kept: &mut usize) -> String {
    let renames: Vec<&str> = block
        .split("rename = \"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .collect();
    let mut block = block.to_string();
    for name in &renames {
        let Some(base) = name.strip_suffix("Refs") else {
            continue;
        };
        let ids = format!("{base}Ids");
        let target = if renames.contains(&ids.as_str()) {
            ids
        } else {
            base.to_string()
        };
        let marker = format!("rename = \"{target}\"");
        let at = block
            .find(&marker)
            .unwrap_or_else(|| panic!("{name} has no {target} field to feed"));
        let close = at + block[at..].find(")]").expect("serde attribute closes");
        let Some(pos) = block[at..close].find(skip) else {
            continue;
        };
        let (head, tail) = block.split_at(at + pos);
        let head = head
            .trim_end()
            .strip_suffix(',')
            .expect("skip follows a comma");
        block = format!("{head}{}", &tail[skip.len()..]);
        *kept += 1;
    }
    block
}

/// The struct, by name, that carries each permitted set of optional query parameters. A set is
/// keyed by its parameter names in declaration order; an operation with any other set fails the
/// build, so a new shape in a new document is a decision rather than a silent new type.
const QUERY_SETS: &[(&[&str], &str)] = &[
    (&["offset", "limit", "filter"], "PageQuery"),
    (&["offset", "limit"], "OffsetLimitQuery"),
    (&["force"], "ForceQuery"),
];

/// The Rust type a path or query parameter is carried in.
#[derive(Clone, Copy, PartialEq)]
enum Scalar {
    Uuid,
    I32,
    Bool,
    String,
}

impl Scalar {
    fn rust(self) -> &'static str {
        match self {
            Self::Uuid => "Uuid",
            Self::I32 => "i32",
            Self::Bool => "bool",
            Self::String => "String",
        }
    }
}

/// One parameter of an operation: the document's name, the field name and its type.
#[derive(Clone)]
struct Param {
    name: String,
    field: String,
    ty: Scalar,
}

/// Why every `writeln!` into a `String` below is followed by an `expect`.
const WRITE: &str = "writing to a String cannot fail";

/// Every `(path, method)` pair of the document, sorted by path and then by (lowercase) HTTP
/// method, so the order of the generated items and of `OPERATION_IDS` does not depend on the
/// key order of the file or of any map it passes through.
fn operation_order(spec: &OpenAPI) -> Vec<(String, String)> {
    let mut order: Vec<(String, String)> = spec
        .paths
        .paths
        .iter()
        .flat_map(|(path, item)| {
            let ReferenceOr::Item(item) = item else {
                panic!("path {path}: not an inline path item");
            };
            item.iter()
                .map(move |(method, _)| (path.clone(), method.to_owned()))
        })
        .collect();
    order.sort();
    order
}

/// Render `pub mod op`'s body: one struct per operation implementing `Operation` (and `Paged`
/// where it pages), the optional query structs it shares, and `OPERATION_IDS`.
fn operations(spec: &OpenAPI, order: &[(String, String)], generator: &Generator) -> String {
    let mut out = String::new();
    let mut ids = Vec::with_capacity(order.len());
    let mut names = BTreeSet::new();
    let mut query_structs: BTreeMap<&str, Vec<Param>> = BTreeMap::new();
    let mut body_types = BTreeSet::new();
    let mut response_types = BTreeSet::new();

    for (template, method) in order {
        let item = match spec.paths.paths.get(template) {
            Some(ReferenceOr::Item(item)) => item,
            _ => panic!("path {template}: not an inline path item"),
        };
        let (_, operation) = item
            .iter()
            .find(|(m, _)| m == method)
            .expect("operation_order read this method from this path item");
        let id = operation
            .operation_id
            .as_deref()
            .unwrap_or_else(|| panic!("{method} {template}: no operationId"));
        let name = id.to_upper_camel_case();
        assert!(
            names.insert(name.clone()),
            "operation {id}: struct {name} is taken"
        );
        ids.push(id);

        let mut path_params = Vec::new();
        let mut required_query = Vec::new();
        let mut optional_query = Vec::new();
        // Path-item parameters apply to every operation under the path; an operation's own
        // parameter with the same name and location replaces one.
        let mut declared: Vec<&Parameter> = Vec::new();
        for parameter in item.parameters.iter().chain(&operation.parameters) {
            let ReferenceOr::Item(parameter) = parameter else {
                panic!("operation {id}: $ref parameters are not supported");
            };
            declared.retain(|p| {
                p.parameter_data_ref().name != parameter.parameter_data_ref().name
                    || std::mem::discriminant(*p) != std::mem::discriminant(parameter)
            });
            declared.push(parameter);
        }
        for parameter in declared {
            let data = parameter.parameter_data_ref();
            let param = Param {
                name: data.name.clone(),
                field: data.name.to_snake_case(),
                ty: scalar(spec, id, data),
            };
            match parameter {
                Parameter::Path { .. } => {
                    assert!(
                        matches!(param.ty, Scalar::Uuid | Scalar::I32),
                        "operation {id}: path parameter {} is neither a uuid nor an integer",
                        param.name
                    );
                    path_params.push(param);
                }
                Parameter::Query { .. } if data.required => required_query.push(param),
                Parameter::Query { .. } => optional_query.push(param),
                _ => panic!(
                    "operation {id}: parameter {} is not in path or query",
                    data.name
                ),
            }
        }

        // `{name}` slots of the template, in template order.
        let mut format_string = String::new();
        let mut format_args = Vec::new();
        let mut used: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut rest = template.as_str();
        while let Some(open) = rest.find('{') {
            let close = open
                + rest[open..]
                    .find('}')
                    .expect("an OpenAPI path template closes every `{`");
            let slot = &rest[open + 1..close];
            let param = path_params
                .iter()
                .find(|p| p.name == slot)
                .unwrap_or_else(|| panic!("operation {id}: no path parameter for {{{slot}}}"));
            assert!(
                used.insert(param.name.as_str()),
                "operation {id}: path parameter {} appears in the template twice",
                param.name
            );
            format_string.push_str(&rest[..open]);
            format_string.push_str("{}");
            format_args.push(format!("self.{}", param.field));
            rest = &rest[close + 1..];
        }
        format_string.push_str(rest);
        if let Some(unused) = path_params.iter().find(|p| !used.contains(p.name.as_str())) {
            panic!(
                "operation {id}: path parameter {} is not in the template",
                unused.name
            );
        }

        let query_set = (!optional_query.is_empty()).then(|| {
            let set: Vec<&str> = optional_query.iter().map(|p| p.name.as_str()).collect();
            let (_, struct_name) = QUERY_SETS
                .iter()
                .find(|(names, _)| *names == set.as_slice())
                .unwrap_or_else(|| panic!("operation {id}: no query struct for {set:?}"));
            *struct_name
        });
        if let Some(struct_name) = query_set {
            match query_structs.get(struct_name) {
                Some(fields) => {
                    for (field, param) in fields.iter().zip(&optional_query) {
                        assert!(
                            field.ty == param.ty,
                            "operation {id}: query parameter {} differs in type from {struct_name}",
                            param.name
                        );
                    }
                }
                None => {
                    query_structs.insert(struct_name, optional_query.clone());
                }
            }
        }
        let paged = ["offset", "limit"].iter().all(|n| {
            optional_query
                .iter()
                .any(|p| p.name == *n && p.ty == Scalar::I32)
        });

        let mut success = operation
            .responses
            .responses
            .iter()
            .filter_map(|(code, response)| match code {
                StatusCode::Code(code) if (200..300).contains(code) => Some(response),
                _ => None,
            });
        let response = success
            .next()
            .unwrap_or_else(|| panic!("operation {id}: no 2xx response"));
        assert!(
            success.next().is_none(),
            "operation {id}: more than one 2xx response; choose which one the client decodes"
        );
        let ReferenceOr::Item(response) = response else {
            panic!("operation {id}: $ref responses are not supported");
        };
        let response_type = json_type(generator, id, &response.content);
        let body_type = match &operation.request_body {
            None => None,
            Some(ReferenceOr::Item(body)) => {
                assert!(
                    body.required,
                    "operation {id}: the request body is optional; the generated field is required"
                );
                json_type(generator, id, &body.content)
            }
            Some(ReferenceOr::Reference { .. }) => {
                panic!("operation {id}: $ref request bodies are not supported")
            }
        };
        if operation.request_body.is_some() && body_type.is_none() {
            panic!("operation {id}: the request body has no content");
        }
        body_types.extend(body_type.clone());
        response_types.extend(response_type.clone());

        // The struct.
        let method_upper = method.to_uppercase();
        writeln!(out, "#[doc = {:?}]", format!("`{method_upper} {template}`")).expect(WRITE);
        if let Some(summary) = &operation.summary {
            writeln!(out, "#[doc = \"\"]\n#[doc = {summary:?}]").expect(WRITE);
        }
        // typify derives no `PartialEq` on the document's types, so an operation that carries
        // a request body can only be `Clone` and `Debug`.
        if body_type.is_some() {
            out.push_str("#[derive(Clone, Debug)]\n");
        } else {
            out.push_str("#[derive(Clone, Debug, PartialEq)]\n");
        }
        let mut fields = String::new();
        for param in path_params.iter().chain(&required_query) {
            writeln!(fields, "pub {}: {},", param.field, param.ty.rust()).expect(WRITE);
        }
        if let Some(struct_name) = query_set {
            writeln!(fields, "pub query: {struct_name},").expect(WRITE);
        }
        if let Some(body) = &body_type {
            writeln!(fields, "pub body: {body},").expect(WRITE);
        }
        if fields.is_empty() {
            writeln!(out, "pub struct {name};").expect(WRITE);
        } else {
            writeln!(out, "pub struct {name} {{ {fields} }}").expect(WRITE);
        }

        // `Operation`.
        let path_body = if format_args.is_empty() {
            format!("String::from({format_string:?})")
        } else {
            format!("format!({format_string:?}, {})", format_args.join(", "))
        };
        let mut query_body = String::new();
        if required_query.is_empty() && query_set.is_none() {
            query_body.push_str("Vec::new()");
        } else {
            query_body.push_str("let mut query = Vec::new();\n");
            for param in &required_query {
                writeln!(
                    query_body,
                    "query.push(({:?}, self.{}.to_string()));",
                    param.name, param.field
                )
                .expect(WRITE);
            }
            for param in query_set.map_or(&[][..], |_| optional_query.as_slice()) {
                writeln!(
                    query_body,
                    "if let Some(value) = &self.query.{} {{ query.push(({:?}, value.to_string())); }}",
                    param.field, param.name
                )
                .expect(WRITE);
            }
            query_body.push_str("query");
        }
        let body_assoc = body_type.as_deref().unwrap_or("()");
        let body_fn = if body_type.is_some() {
            "&self.body"
        } else {
            "&()"
        };
        writeln!(
            out,
            "impl Operation for {name} {{\n\
             const ID: &'static str = {id:?};\n\
             const METHOD: Method = Method::{method_upper};\n\
             type Body = {body_assoc};\n\
             type Response = {response};\n\
             fn path(&self) -> String {{ {path_body} }}\n\
             fn query(&self) -> Vec<(&'static str, String)> {{ {query_body} }}\n\
             fn body(&self) -> &Self::Body {{ {body_fn} }}\n\
             }}",
            response = response_type.as_deref().unwrap_or("()"),
        )
        .expect(WRITE);

        if paged {
            writeln!(
                out,
                "impl Paged for {name} {{\n\
                 fn page(mut self, offset: i32, limit: i32) -> Self {{\n\
                 self.query.offset = Some(offset);\n\
                 self.query.limit = Some(limit);\n\
                 self\n\
                 }}\n\
                 }}"
            )
            .expect(WRITE);
        }
    }

    // Every body type is sent as JSON and every response type is read as JSON; the traits'
    // default methods do both, so the impls are empty. `()` has its own impls in the crate.
    for ty in &body_types {
        writeln!(out, "impl Encode for {ty} {{}}").expect(WRITE);
    }
    for ty in &response_types {
        writeln!(out, "impl Decode for {ty} {{}}").expect(WRITE);
    }

    for (struct_name, fields) in &query_structs {
        let names: Vec<String> = fields.iter().map(|p| format!("`{}`", p.name)).collect();
        writeln!(
            out,
            "#[doc = {:?}]\n#[derive(Clone, Debug, Default, PartialEq)]\npub struct {struct_name} {{",
            format!("Optional query parameters {}; `None` is not sent.", names.join(", "))
        )
        .expect(WRITE);
        for param in fields {
            writeln!(out, "pub {}: Option<{}>,", param.field, param.ty.rust()).expect(WRITE);
        }
        out.push_str("}\n");
    }

    writeln!(
        out,
        "/// The `operationId` of every operation in the document, sorted by path and then by\n\
         /// HTTP method.\n\
         pub const OPERATION_IDS: &[&str] = &{ids:?};"
    )
    .expect(WRITE);
    out
}

/// The type a path or query parameter is carried in, by its schema.
fn scalar(spec: &OpenAPI, id: &str, data: &ParameterData) -> Scalar {
    let ParameterSchemaOrContent::Schema(schema) = &data.format else {
        panic!("operation {id}: parameter {} has no schema", data.name);
    };
    match schema {
        ReferenceOr::Item(schema) => match &schema.schema_kind {
            SchemaKind::Type(Type::String(s)) => match &s.format {
                VariantOrUnknownOrEmpty::Unknown(format) if format == "uuid" => Scalar::Uuid,
                _ => Scalar::String,
            },
            SchemaKind::Type(Type::Integer(i)) => {
                assert!(
                    matches!(
                        &i.format,
                        VariantOrUnknownOrEmpty::Item(IntegerFormat::Int32)
                            | VariantOrUnknownOrEmpty::Empty
                    ),
                    "operation {id}: integer parameter {} has a format other than int32",
                    data.name
                );
                Scalar::I32
            }
            SchemaKind::Type(Type::Boolean(_)) => Scalar::Bool,
            _ => panic!(
                "operation {id}: parameter {} has an unsupported schema",
                data.name
            ),
        },
        // A query parameter that refers to a named schema is still sent as one string. The
        // document points `getDeviceTagPage`'s `filter` at `FilterExpression`, an object that
        // describes the filter grammar; every other `filter` is a plain string.
        ReferenceOr::Reference { reference } => {
            let name = reference.rsplit('/').next().unwrap_or(reference);
            let target = spec.components.as_ref().and_then(|c| c.schemas.get(name));
            assert!(
                matches!(
                    target,
                    Some(ReferenceOr::Item(Schema {
                        schema_kind: SchemaKind::Type(Type::String(_) | Type::Object(_)),
                        ..
                    }))
                ),
                "operation {id}: parameter {} refers to schema {name}, which is missing or neither a string nor an object",
                data.name
            );
            Scalar::String
        }
    }
}

/// `types::<Name>` for an `application/json` body that refers to a named schema, `None` for no
/// content. Anything else fails the build, as does a name typify did not generate.
fn json_type(generator: &Generator, id: &str, content: &Content) -> Option<String> {
    if content.is_empty() {
        return None;
    }
    let schema = match (content.len(), content.get("application/json")) {
        (
            1,
            Some(MediaType {
                schema: Some(schema),
                ..
            }),
        ) => schema,
        _ => panic!("operation {id}: content other than one application/json schema"),
    };
    let ReferenceOr::Reference { reference } = schema else {
        panic!("operation {id}: an inline application/json schema");
    };
    // typify names a type by the UpperCamelCase of its schema name (`DPIApplicationPage`
    // becomes `DpiApplicationPage`); the typespace check below catches any further divergence.
    let name = reference
        .rsplit('/')
        .next()
        .unwrap_or(reference)
        .to_upper_camel_case();
    assert!(
        generator.typespace().iter_types().any(|t| t.name() == name),
        "operation {id}: type {name} not in typespace"
    );
    Some(format!("types::{name}"))
}

/// Returns the distinct shapes (as JSON text) of the secret-valued string properties, each
/// marked with `format: password`, for `main` to register as conversions to `Secret`.
fn normalize(doc: &mut Value) -> BTreeSet<String> {
    doc["openapi"] = json!("3.0.3");
    if let Some(info) = doc.get_mut("info").and_then(Value::as_object_mut)
        && info
            .get("license")
            .is_some_and(|l| l.as_object().is_some_and(Map::is_empty))
    {
        info.remove("license");
    }

    let schemas = doc
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
        .expect("components.schemas");
    flatten_hierarchies(schemas);
    coerce_numeric_literals(schemas);
    relax_known_deviations(schemas);
    let mut secret_shapes = BTreeSet::new();
    for schema in schemas.values_mut() {
        mark_secret_properties(schema, &mut secret_shapes);
    }
    assert!(
        !secret_shapes.is_empty(),
        "no secret-valued string property in the document; `is_secret_key` no longer matches it"
    );
    add_spec_schemas(schemas);
    for path in doc["paths"].as_object_mut().expect("paths").values_mut() {
        coerce_numeric_literals_in(path);
    }
    rename_schemas(doc);
    secret_shapes
}

/// Give every string property whose name [`is_secret_key`] the OpenAPI `format: password`, and
/// collect the property schemas so marked, without title and description, which typify ignores
/// when it matches a conversion. Runs before the `Spec…` copies are made so they inherit it.
fn mark_secret_properties(node: &mut Value, shapes: &mut BTreeSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::Object(props)) = map.get_mut("properties") {
                for (key, prop) in props.iter_mut() {
                    if is_secret_key(key)
                        && prop.get("type").and_then(Value::as_str) == Some("string")
                    {
                        assert!(
                            prop.get("format").is_none(),
                            "secret property {key} already has a format"
                        );
                        prop["format"] = json!("password");
                        let mut shape = prop.clone();
                        if let Some(shape) = shape.as_object_mut() {
                            shape.remove("title");
                            shape.remove("description");
                        }
                        // serde_json's maps are sorted, so the text is canonical.
                        shapes.insert(shape.to_string());
                    }
                }
            }
            map.values_mut()
                .for_each(|v| mark_secret_properties(v, shapes));
        }
        Value::Array(values) => values
            .iter_mut()
            .for_each(|v| mark_secret_properties(v, shapes)),
        _ => {}
    }
}

/// Places where consoles are known to send responses the API document says are impossible.
/// Each entry is `(schema, property)`; the property is dropped from `required` so the response
/// decodes with the field absent. Entries are kept until the document (or the console) is fixed.
const KNOWN_DEVIATIONS: &[(&str, &str)] = &[
    // The WiFi broadcast list returns `"hotspotConfiguration": {}` for a broadcast with a
    // hotspot enabled; the document requires `type` there.
    ("IntegrationWifiHotspotConfigurationOverviewDto", "type"),
];

fn relax_known_deviations(schemas: &mut Map<String, Value>) {
    for (schema, property) in KNOWN_DEVIATIONS {
        let required = schemas
            .get_mut(*schema)
            .and_then(|s| s.get_mut("required"))
            .and_then(Value::as_array_mut)
            .unwrap_or_else(|| panic!("known deviation: schema {schema} has no required list"));
        let before = required.len();
        required.retain(|r| r.as_str() != Some(property));
        assert_ne!(
            before,
            required.len(),
            "known deviation: {schema}.{property} was not required"
        );
    }
}

/// Create/update schemas that get a `Spec` twin (see module docs, step 6).
const SPEC_ROOTS: &[&str] = &[
    "Create or update Network",
    "Wifi broadcast create or update",
    "Create or update firewall zone",
    "Create or update firewall policy",
    "IntegrationFirewallPolicyOrderingDto",
    "Create or update DNS policy",
    "ACL rule update",
    "ACL rule ordering",
    "Create or update traffic matching list",
];

/// Lower-cased fragments of an id field's name that identify a writable object kind.
const REFERENCEABLE: &[&str] = &[
    "network",
    "zone",
    "firewallpolicy",
    "trafficmatchinglist",
    "aclrule",
];

const SPEC_PREFIX: &str = "Spec ";
const REFERENCE_SCHEMA: &str = "Resource reference";
const SECRET_REFERENCE_SCHEMA: &str = "Secret key reference";

/// Whether a property name denotes a secret. Mirrors `redact::is_secret_key` in the crate, which
/// a build script cannot call; the two must agree so every redacted field has a `…SecretRef`.
fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("passphrase")
        || k.contains("password")
        || k.contains("secret")
        || k.contains("presharedkey")
        || k == "psk"
}

fn add_spec_schemas(schemas: &mut Map<String, Value>) {
    schemas.insert(
        REFERENCE_SCHEMA.to_string(),
        json!({
            "type": "object",
            "description": "Reference to a resource of the matching kind in the same namespace.",
            "required": ["name"],
            "properties": { "name": { "type": "string", "description": "metadata.name of the referenced resource." } }
        }),
    );

    schemas.insert(
        SECRET_REFERENCE_SCHEMA.to_string(),
        json!({
            "type": "object",
            "description": "A key in a Secret in the same namespace.",
            "required": ["name", "key"],
            "properties": {
                "name": { "type": "string", "description": "metadata.name of the Secret." },
                "key": { "type": "string", "description": "Key in the Secret's data." }
            }
        }),
    );

    // Everything reachable from the roots is copied, so the copies form a closed tree.
    let mut reachable: Vec<String> = Vec::new();
    let mut stack: Vec<String> = SPEC_ROOTS.iter().map(|s| s.to_string()).collect();
    while let Some(name) = stack.pop() {
        if reachable.contains(&name) {
            continue;
        }
        let schema = schemas
            .get(&name)
            .unwrap_or_else(|| panic!("spec root or dependency {name:?} missing"));
        let mut refs = Vec::new();
        collect_refs(schema, &mut refs);
        stack.extend(refs);
        reachable.push(name);
    }

    let originals = schemas.clone();
    for name in &reachable {
        let mut copy = schemas[name].clone();
        referencify(&mut copy, &originals, name);
        secretify(&mut copy);
        prefix_refs(&mut copy, &reachable);
        schemas.insert(format!("{SPEC_PREFIX}{name}"), copy);
    }
}

fn collect_refs(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get("$ref") {
                out.push(schema_name(r).to_string());
            }
            map.values().for_each(|v| collect_refs(v, out));
        }
        Value::Array(values) => values.iter().for_each(|v| collect_refs(v, out)),
        _ => {}
    }
}

/// Point `$ref`s (and discriminator mappings) at the `Spec` copies.
fn prefix_refs(node: &mut Value, reachable: &[String]) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref")
                && let Some(name) = r.strip_prefix("#/components/schemas/")
                && reachable.iter().any(|n| n == name)
            {
                *r = format!("#/components/schemas/{SPEC_PREFIX}{name}");
            }
            if let Some(Value::Object(mapping)) = map.get_mut("mapping") {
                for v in mapping.values_mut() {
                    if let Value::String(r) = v
                        && let Some(name) = r.strip_prefix("#/components/schemas/")
                        && reachable.iter().any(|n| n == name)
                    {
                        *r = format!("#/components/schemas/{SPEC_PREFIX}{name}");
                    }
                }
            }
            map.values_mut().for_each(|v| prefix_refs(v, reachable));
        }
        Value::Array(values) => values.iter_mut().for_each(|v| prefix_refs(v, reachable)),
        _ => {}
    }
}

/// `fooId: uuid` -> optional `fooId` + `fooRef`; `fooIds: [uuid]` -> optional `fooIds` + `fooRefs`.
fn referencify(node: &mut Value, schemas: &Map<String, Value>, parent: &str) {
    let Value::Object(map) = node else {
        if let Value::Array(values) = node {
            values
                .iter_mut()
                .for_each(|v| referencify(v, schemas, parent));
        }
        return;
    };
    let parent_lowered: String = parent
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if let Some(Value::Object(props)) = map.get("properties").cloned().as_ref() {
        let mut additions: Vec<(String, Value)> = Vec::new();
        let mut relaxed: Vec<String> = Vec::new();
        for (key, prop) in props {
            let Some((base, plural)) = id_field(key, prop, schemas) else {
                continue;
            };
            // The field's own name says what it references (`zoneId`), or, for the id lists
            // of an ordering object (`afterSystemDefined: [uuid]`), the schema that holds it.
            let lowered = base.to_ascii_lowercase();
            let named = REFERENCEABLE.iter().any(|k| lowered.contains(k));
            let inherited = plural
                && !key.ends_with("Ids")
                && REFERENCEABLE.iter().any(|k| parent_lowered.contains(k));
            if !named && !inherited {
                continue;
            }
            let reference = json!({ "$ref": format!("#/components/schemas/{REFERENCE_SCHEMA}") });
            let (ref_key, schema) = if plural {
                (
                    format!("{base}Refs"),
                    json!({
                        "type": "array",
                        "items": reference,
                        "description": format!("Resources whose ids are appended to {key}.")
                    }),
                )
            } else {
                let mut r = reference;
                r["description"] = json!(format!("Resource whose id is used as {key}."));
                (format!("{base}Ref"), r)
            };
            additions.push((ref_key, schema));
            relaxed.push(key.clone());
        }
        if let Some(Value::Object(props)) = map.get_mut("properties") {
            for (k, v) in additions {
                props.insert(k, v);
            }
        }
        if let Some(Value::Array(required)) = map.get_mut("required") {
            required.retain(|r| !relaxed.iter().any(|k| r == k));
        }
    }
    map.values_mut()
        .for_each(|v| referencify(v, schemas, parent));
}

/// `passphrase: string` -> optional `passphrase` + `passphraseSecretRef`.
fn secretify(node: &mut Value) {
    let Value::Object(map) = node else {
        if let Value::Array(values) = node {
            values.iter_mut().for_each(secretify);
        }
        return;
    };
    if let Some(Value::Object(props)) = map.get("properties").cloned().as_ref() {
        let secret_keys: Vec<&String> = props
            .iter()
            .filter(|(key, prop)| {
                is_secret_key(key) && prop.get("type").and_then(Value::as_str) == Some("string")
            })
            .map(|(key, _)| key)
            .collect();
        if let Some(Value::Object(props)) = map.get_mut("properties") {
            for key in &secret_keys {
                props.insert(
                    format!("{key}SecretRef"),
                    json!({
                        "$ref": format!("#/components/schemas/{SECRET_REFERENCE_SCHEMA}"),
                        "description": format!("Secret key whose value is used as {key}.")
                    }),
                );
            }
        }
        if let Some(Value::Array(required)) = map.get_mut("required") {
            required.retain(|r| !secret_keys.iter().any(|k| r == *k));
        }
    }
    map.values_mut().for_each(secretify);
}

/// `(base, is_plural)` when `key` names a uuid id field, directly or through a named array
/// schema (`orderedFirewallPolicyIds: $ref OrderedFirewallPolicyIDs`).
fn id_field<'a>(
    key: &'a str,
    prop: &Value,
    schemas: &Map<String, Value>,
) -> Option<(&'a str, bool)> {
    let is_uuid = |v: &Value| v.get("format").and_then(Value::as_str) == Some("uuid");
    let resolved = match prop.get("$ref").and_then(Value::as_str) {
        Some(r) => schemas.get(schema_name(r))?,
        None => prop,
    };
    if let Some(base) = key.strip_suffix("Ids")
        && resolved.get("type").and_then(Value::as_str) == Some("array")
        && resolved.get("items").is_some_and(is_uuid)
    {
        return Some((base, true));
    }
    if let Some(base) = key.strip_suffix("Id")
        && is_uuid(prop)
    {
        return Some((base, false));
    }
    if resolved.get("type").and_then(Value::as_str) == Some("array")
        && resolved.get("items").is_some_and(is_uuid)
    {
        return Some((key, true));
    }
    None
}

fn schema_name(reference: &str) -> &str {
    reference.rsplit('/').next().unwrap_or(reference)
}

/// Rewrite `base + allOf subtypes` into `oneOf` tagged unions.
fn flatten_hierarchies(schemas: &mut Map<String, Value>) {
    let bases: Vec<String> = schemas
        .iter()
        .filter(|(_, s)| {
            s.get("oneOf").is_none()
                && s.pointer("/discriminator/mapping")
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty())
        })
        .map(|(name, _)| name.clone())
        .collect();

    for base_name in bases {
        let base = schemas[&base_name].clone();
        let tag = base["discriminator"]["propertyName"]
            .as_str()
            .expect("discriminator.propertyName")
            .to_string();
        let mapping = base["discriminator"]["mapping"]
            .as_object()
            .expect("discriminator.mapping")
            .clone();

        // Several tag values may share one subtype schema (the IPv6 named protocols all map
        // to one DTO), so the tag is pinned to every value that selects the schema.
        let mut by_schema: Vec<(String, Vec<String>)> = Vec::new();
        for (tag_value, reference) in &mapping {
            let sub_name = schema_name(reference.as_str().expect("mapping value is a $ref"));
            match by_schema.iter_mut().find(|(n, _)| n == sub_name) {
                Some((_, values)) => values.push(tag_value.clone()),
                None => by_schema.push((sub_name.to_string(), vec![tag_value.clone()])),
            }
        }
        let mut variants = Vec::with_capacity(by_schema.len());
        for (sub_name, tag_values) in by_schema {
            let sub = schemas[&sub_name].clone();
            let mut merged = match sub.get("allOf").and_then(Value::as_array) {
                Some(parts) => merge_all_of(schemas, &base_name, &base, parts, &sub),
                None => sub,
            };
            pin_tag(&mut merged, &tag, &tag_values);
            schemas.insert(sub_name.clone(), merged);
            variants.push(json!({ "$ref": format!("#/components/schemas/{sub_name}") }));
        }

        let mut union = json!({
            "oneOf": variants,
            "discriminator": { "propertyName": tag, "mapping": mapping },
        });
        if let Some(d) = base.get("description") {
            union["description"] = d.clone();
        }
        schemas.insert(base_name, union);
    }
}

fn merge_all_of(
    schemas: &Map<String, Value>,
    base_name: &str,
    base: &Value,
    parts: &[Value],
    sub: &Value,
) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<Value> = Vec::new();
    let mut merged = json!({ "type": "object" });
    for part in parts {
        let source = match part.get("$ref").and_then(Value::as_str) {
            Some(r) if schema_name(r) == base_name => base,
            Some(r) => &schemas[schema_name(r)],
            None => part,
        };
        if let Some(p) = source.get("properties").and_then(Value::as_object) {
            properties.extend(p.clone());
        }
        if let Some(r) = source.get("required").and_then(Value::as_array) {
            required.extend(r.iter().cloned());
        }
        if part.get("$ref").is_none() {
            for key in ["description", "title"] {
                if let Some(v) = part.get(key) {
                    merged[key] = v.clone();
                }
            }
        }
    }
    if let Some(d) = sub.get("description") {
        merged["description"] = d.clone();
    }
    required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    required.dedup();
    merged["properties"] = Value::Object(properties);
    merged["required"] = Value::Array(required);
    merged
}

fn pin_tag(schema: &mut Value, tag: &str, values: &[String]) {
    schema["properties"][tag] = json!({ "type": "string", "enum": values });
    let required = schema["required"].as_array_mut();
    match required {
        Some(r) if !r.iter().any(|v| v == tag) => r.push(json!(tag)),
        Some(_) => {}
        None => schema["required"] = json!([tag]),
    }
}

fn coerce_numeric_literals(schemas: &mut Map<String, Value>) {
    for schema in schemas.values_mut() {
        coerce_numeric_literals_in(schema);
    }
}

fn coerce_numeric_literals_in(node: &mut Value) {
    match node {
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str).map(str::to_owned);
            if let Some(ty) = ty.as_deref()
                && matches!(ty, "integer" | "number" | "boolean")
            {
                for key in ["default", "example"] {
                    if let Some(Value::String(s)) = map.get(key) {
                        match coerce(ty, s) {
                            Some(v) => {
                                map.insert(key.to_string(), v);
                            }
                            None => {
                                map.remove(key);
                            }
                        }
                    }
                }
                if let Some(Value::Array(values)) = map.get_mut("enum") {
                    for v in values.iter_mut() {
                        if let Value::String(s) = v
                            && let Some(c) = coerce(ty, s)
                        {
                            *v = c;
                        }
                    }
                }
            }
            for v in map.values_mut() {
                coerce_numeric_literals_in(v);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(coerce_numeric_literals_in),
        _ => {}
    }
}

fn coerce(ty: &str, s: &str) -> Option<Value> {
    match ty {
        "integer" => s.parse::<i64>().ok().map(Value::from),
        "number" => s.parse::<f64>().ok().map(Value::from),
        "boolean" => s.parse::<bool>().ok().map(Value::from),
        _ => None,
    }
}

/// `"Create or update Network"` -> `CreateOrUpdateNetwork`, keeping existing CamelCase intact.
fn identifier(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            let first = chars
                .next()
                .map(|c| c.to_ascii_uppercase())
                .unwrap_or_default();
            format!("{first}{}", chars.as_str())
        })
        .collect()
}

fn rename_schemas(doc: &mut Value) {
    let schemas = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("components.schemas");
    let mut renames: BTreeMap<String, String> = BTreeMap::new();
    let mut taken: BTreeMap<String, String> = BTreeMap::new();
    for name in schemas.keys() {
        let base = identifier(name);
        let mut candidate = base.clone();
        let mut n = 2;
        while taken.contains_key(&candidate) {
            candidate = format!("{base}{n}");
            n += 1;
        }
        taken.insert(candidate.clone(), name.clone());
        renames.insert(name.clone(), candidate);
    }

    rewrite_refs(doc, &renames);
    let schemas = doc
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
        .expect("components.schemas");
    let old = std::mem::take(schemas);
    for (name, schema) in old {
        schemas.insert(renames[&name].clone(), schema);
    }
}

fn rewrite_refs(node: &mut Value, renames: &BTreeMap<String, String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref")
                && let Some(stripped) = r.strip_prefix("#/components/schemas/")
                && let Some(new) = renames.get(stripped)
            {
                *r = format!("#/components/schemas/{new}");
            }
            for v in map.values_mut() {
                rewrite_refs(v, renames);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|v| rewrite_refs(v, renames)),
        _ => {}
    }
}
