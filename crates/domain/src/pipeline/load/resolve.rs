//! Phase 2: reserved names refused, imports matched to the given packs, one namespace per
//! category, and calls, action-valued parameters, agents and file references resolved. After the
//! merge, each pack entry's local file references are written in full as pack references, and the
//! files the merged namespace references are hashed into the program manifest ([`Ir::files`]).
//! Last, every served kind schema is compiled ([`kind_schemas`]) into [`Ir::schemas`]. A file
//! reference absent from its listing is `missing_file` on the referencing document, with the
//! missing file as a related place.
//!
//! Each definition copied into the namespace and each resolved call record, one for a call and
//! one for each action-valued parameter it gives, pays from the load's budget before it is kept,
//! as each kind's schema file and its patterns do before they are checked ([`kind_schemas`]);
//! past the budget the phase gives one `expansion_too_large`, naming the definition, the call as
//! written or the kind.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::{Defined, Ir, Namespace, ParsedDocument, ResolvedCall, Target};
use super::kind_schemas;
use super::limits::{Budget, Findings, STEP, Work, size};
use super::program::{FileOrigin, ProgramFile};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, Origin, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, ParamDecl};
use crate::pipeline::agent::{Agent, CustomKind, FrontmatterDecl};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::document::{Import, PackName, Pipeline, Tag};
use crate::pipeline::refs::{CallPath, FileRef, PackRef, ParamArg, ParamValue};
use crate::pipeline::reserved::{self, BUILTIN_ACTIONS};
use crate::pipeline::scalar::Name;

/// Phase 2: fills `ir.namespace` and `ir.calls`, and returns every error it finds. Only the
/// project's documents and those of the packs its imports match are checked: a given pack that
/// no import matches is ignored.
pub(super) fn resolve(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut budget = std::mem::take(&mut ir.budget);
    let mut findings = std::mem::take(&mut ir.findings);
    let resolved = resolve_within(ir, &mut budget, &mut findings);
    ir.budget = budget;
    ir.findings = findings;
    match resolved {
        Ok((namespace, calls, files, schemas, errors)) => {
            ir.namespace = namespace;
            ir.calls = calls;
            ir.files = files;
            ir.schemas = schemas;
            errors
        }
        Err(refused) => refused.into_iter().collect(),
    }
}

/// What phase 2 fills: the namespace, the resolved calls, the referenced files and the compiled
/// kind schemas, with every error found.
type Resolved = (
    Namespace,
    Vec<ResolvedCall>,
    BTreeMap<String, ProgramFile>,
    BTreeMap<Name, kind_schemas::KindSchema>,
    Vec<LoadError>,
);

/// Phase 2 within the budget: `Err` with the one `expansion_too_large` once it is spent.
fn resolve_within(
    ir: &Ir,
    budget: &mut Budget,
    findings: &mut Findings,
) -> Result<Resolved, Option<LoadError>> {
    let mut errors = Vec::new();
    let imported = match_imports(ir, &mut errors);
    check_manifests(ir, &imported, &mut errors);
    let scope: Vec<&ParsedDocument> = ir
        .documents
        .iter()
        .filter(|document| document.pack.is_none_or(|pack| imported.contains(&pack)))
        .collect();
    for document in &scope {
        refuse_reserved(document, &mut errors);
        refuse_pack_imports(document, &mut errors);
    }
    let mut namespace = merge(&scope, budget, findings, &mut errors)?;
    let files = qualify_and_list(ir, &mut namespace, &imported);
    let mut calls = Vec::new();
    for document in &scope {
        resolve_agents(document, &namespace, &mut errors);
        resolve_files(ir, document, &imported, &mut errors);
        resolve_calls(document, &namespace, budget, &mut calls, &mut errors)?;
    }
    let (schemas, schema_errors) =
        kind_schemas::check(ir, &namespace, &files, &imported, budget, findings)?;
    errors.extend(schema_errors);
    Ok((namespace, calls, files, schemas, errors))
}

/// The file positions of an agent: its fragments.
fn agent_files(agent: &mut Agent) -> impl Iterator<Item = &mut FileRef> {
    agent.fragments.iter_mut()
}

/// The file positions of an action: an agent action's fragments.
fn action_files(action: &mut Action) -> impl Iterator<Item = &mut FileRef> {
    match &mut action.impl_ {
        ActionImpl::Agent { fragments, .. } => Some(fragments.iter_mut()),
        _ => None,
    }
    .into_iter()
    .flatten()
}

/// The file positions of a custom kind: its frontmatter schema, template and instructions.
fn kind_files(kind: &mut CustomKind) -> impl Iterator<Item = &mut FileRef> {
    let schema = match &mut kind.frontmatter {
        Some(FrontmatterDecl::Schema(schema)) => Some(schema),
        _ => None,
    };
    [kind.template.as_mut(), kind.instructions.as_mut(), schema]
        .into_iter()
        .flatten()
}

/// Calls `visit` with every file position of every namespace entry and the file that defines
/// the entry.
fn visit_files(namespace: &mut Namespace, visit: &mut impl FnMut(&SourceFile, &mut FileRef)) {
    for defined in namespace.agents.values_mut() {
        agent_files(&mut defined.value).for_each(|r| visit(&defined.file, r));
    }
    for defined in namespace.actions.values_mut() {
        action_files(&mut defined.value).for_each(|r| visit(&defined.file, r));
    }
    for defined in namespace.kinds.values_mut() {
        kind_files(&mut defined.value).for_each(|r| visit(&defined.file, r));
    }
}

/// Writes every local file reference of a pack entry in full, `@<owner>/<pack>/<path>`, so that
/// each reference that reaches a pack file is a pack reference, and returns the files the merged
/// namespace references, by the reference as it now writes them ([`serve`]).
fn qualify_and_list(
    ir: &Ir,
    namespace: &mut Namespace,
    imported: &BTreeSet<usize>,
) -> BTreeMap<String, ProgramFile> {
    let mut files = BTreeMap::new();
    visit_files(namespace, &mut |file, reference| {
        if let (Origin::Pack { name, .. }, FileRef::Local(local)) = (&file.origin, &*reference) {
            *reference = FileRef::Pack(PackRef {
                owner: name.owner.to_string(),
                pack: name.pack.to_string(),
                path: local.as_str().to_owned(),
            });
        }
        if let Some(served) = serve(ir, imported, file, reference) {
            files.insert(reference.to_string(), served);
        }
    });
    files
}

/// The file that serves `reference`, written in an entry `file` defines: a local reference of a
/// project entry is the project's file; a pack file is the project's
/// `pipelines/overrides/<owner>/<pack>/<path>` when the project lists it, else the imported pack's
/// file. `None` when no imported pack or no listing serves it; the per-document checks report it.
fn serve(
    ir: &Ir,
    imported: &BTreeSet<usize>,
    file: &SourceFile,
    reference: &FileRef,
) -> Option<ProgramFile> {
    let project = &ir.input.project.listing;
    match reference {
        FileRef::Local(local) if file.origin == Origin::Project => project
            .get(local.as_str())
            .map(|sha256| ProgramFile::new(FileOrigin::Project, local.as_str(), sha256)),
        FileRef::Local(_) => None,
        FileRef::Pack(pack) => {
            let overridden = format!(
                "pipelines/overrides/{}/{}/{}",
                pack.owner, pack.pack, pack.path
            );
            if let Some(sha256) = project.get(&overridden) {
                return Some(ProgramFile::new(FileOrigin::Project, overridden, sha256));
            }
            let given = ir.packs.iter().find(|given| {
                imported.contains(&given.input)
                    && given.owner.as_str() == pack.owner
                    && given.manifest.name.as_str() == pack.pack
            })?;
            let sha256 = ir.input.packs.get(given.input)?.listing.get(&pack.path)?;
            let origin = FileOrigin::Pack {
                name: PackName {
                    owner: given.owner.clone(),
                    pack: given.manifest.name.clone(),
                },
                version: given.manifest.version,
            };
            Some(ProgramFile::new(origin, pack.path.as_str(), sha256))
        }
    }
}

fn reserved_name(file: &SourceFile, entry: EntryRef, name: &str, what: &str) -> LoadError {
    LoadError::new(
        LoadErrorCode::ReservedName,
        file.clone(),
        format!("`{name}` is a reserved word, never {what}"),
    )
    .with_entry(entry)
}

/// Refuses a reserved word as an agent, kind, action or pipeline name, and as an `as:` name.
fn refuse_reserved(document: &ParsedDocument, errors: &mut Vec<LoadError>) {
    let file = &document.file;
    let names = [
        (
            EntryCategory::Agent,
            keys(&document.agents),
            "an agent name",
        ),
        (EntryCategory::Kind, keys(&document.kinds), "a kind name"),
        (
            EntryCategory::Action,
            keys(&document.actions),
            "an action name",
        ),
        (
            EntryCategory::Pipeline,
            keys(&document.pipelines),
            "a pipeline name",
        ),
    ];
    for (category, names, what) in names {
        for name in names {
            if reserved::is_reserved(name.as_str()) {
                let entry = EntryRef::new(category, name.as_str());
                errors.push(reserved_name(file, entry, name.as_str(), what));
            }
        }
    }
    let (pipelines, actions) = holders(document);
    visit_sites(pipelines, actions, &mut |_, entry, path, site| {
        if let Some(as_) = &site.as_
            && reserved::is_reserved(as_.as_str())
        {
            errors.push(
                reserved_name(file, entry.clone(), as_.as_str(), "an `as:` name")
                    .with_call_path(path.clone()),
            );
        }
    });
}

fn keys<T>(map: &BTreeMap<Name, T>) -> Vec<&Name> {
    map.keys().collect()
}

/// One import, where it is written.
struct ImportSite<'a> {
    file: &'a SourceFile,
    import: &'a Import,
}

impl ImportSite<'_> {
    fn error(&self, code: LoadErrorCode, message: impl Into<String>) -> LoadError {
        LoadError::new(code, self.file.clone(), message).with_entry(EntryRef::new(
            EntryCategory::Import,
            self.import.pack.to_string(),
        ))
    }
}

/// Refuses every `imports` entry of an imported pack's document.
fn refuse_pack_imports(document: &ParsedDocument, errors: &mut Vec<LoadError>) {
    if document.pack.is_none() {
        return;
    }
    for import in &document.imports {
        let site = ImportSite {
            file: &document.file,
            import,
        };
        errors.push(site.error(
            LoadErrorCode::PackImport,
            "a pipeline pack's document holds no `imports`",
        ));
    }
}

/// Matches the project's imports to the given packs, and returns the indices in
/// [`super::LoadInput::packs`] of the packs that join the namespace.
fn match_imports(ir: &Ir, errors: &mut Vec<LoadError>) -> BTreeSet<usize> {
    let mut by_pack: BTreeMap<&PackName, Vec<ImportSite<'_>>> = BTreeMap::new();
    let project = ir
        .documents
        .iter()
        .filter(|document| document.pack.is_none());
    for document in project {
        for import in &document.imports {
            let site = ImportSite {
                file: &document.file,
                import,
            };
            if import.tag.pack != import.pack.pack {
                errors.push(site.error(
                    LoadErrorCode::TagMismatch,
                    format!(
                        "the tag `{}` names another pack than `{}`",
                        import.tag, import.pack
                    ),
                ));
            } else {
                by_pack.entry(&import.pack).or_default().push(site);
            }
        }
    }
    let mut imported = BTreeSet::new();
    for (pack, sites) in by_pack {
        let tags: BTreeSet<&Tag> = sites.iter().map(|site| &site.import.tag).collect();
        if tags.len() > 1 {
            let related: Vec<(SourceFile, CallPath)> = sites
                .iter()
                .map(|site| (site.file.clone(), CallPath(Vec::new())))
                .collect();
            for site in &sites {
                errors.push(
                    site.error(
                        LoadErrorCode::DuplicatePack,
                        format!("`{pack}` is imported with more than one tag"),
                    )
                    .with_related(related.clone()),
                );
            }
            continue;
        }
        let tag = sites[0].import.tag.clone();
        let matches: Vec<_> = ir
            .packs
            .iter()
            .filter(|given| {
                given.owner == pack.owner
                    && given.manifest.name == pack.pack
                    && given.manifest.version == tag.version
            })
            .collect();
        match matches.as_slice() {
            [] => {
                for site in &sites {
                    errors.push(site.error(
                        LoadErrorCode::MissingPack,
                        format!("no given pipeline pack is `{pack}` at `{tag}`"),
                    ));
                }
            }
            [given] => {
                imported.insert(given.input);
            }
            several => {
                let related: Vec<(SourceFile, CallPath)> = several
                    .iter()
                    .map(|given| (given.file.clone(), CallPath(Vec::new())))
                    .collect();
                for site in &sites {
                    errors.push(
                        site.error(
                            LoadErrorCode::DuplicatePack,
                            format!("more than one given pipeline pack is `{pack}` at `{tag}`"),
                        )
                        .with_related(related.clone()),
                    );
                }
            }
        }
    }
    imported
}

/// Checks each imported pack's `documents`: `.yaml` paths, each supplied and in the listing.
fn check_manifests(ir: &Ir, imported: &BTreeSet<usize>, errors: &mut Vec<LoadError>) {
    for given in ir
        .packs
        .iter()
        .filter(|given| imported.contains(&given.input))
    {
        let input = &ir.input.packs[given.input];
        for path in &given.manifest.documents {
            let path = path.as_str();
            let supplied = input.documents.iter().any(|(document, _)| document == path);
            let listed = input.listing.contains_key(path);
            let message = if !path.ends_with(".yaml") {
                "a pack's document is a `.yaml` file"
            } else if !supplied || !listed {
                "the pack holds no such document"
            } else {
                continue;
            };
            errors.push(
                LoadError::new(LoadErrorCode::MissingFile, given.file.clone(), message)
                    .with_entry(EntryRef::new(EntryCategory::Manifest, path)),
            );
        }
    }
}

/// One definition of a name in a category, before the merge.
type Definitions<'a, T> = BTreeMap<&'a Name, Vec<(&'a SourceFile, &'a T)>>;

/// Merges one category: two definitions in the project, or two across the imported packs, are a
/// `duplicate_name` per definition, each with the others as related places while the phase's
/// findings have room; a project entry replaces a pack entry whole. Each definition pays a step
/// and the length of its file's path before it is copied.
fn merge_category<'a, T: Clone + 'a>(
    scope: &[&'a ParsedDocument],
    category: EntryCategory,
    entries: impl Fn(&'a ParsedDocument) -> &'a BTreeMap<Name, T>,
    budget: &mut Budget,
    findings: &mut Findings,
    errors: &mut Vec<LoadError>,
) -> Result<BTreeMap<Name, Defined<T>>, Option<LoadError>> {
    let mut project: Definitions<'a, T> = BTreeMap::new();
    let mut packs: Definitions<'a, T> = BTreeMap::new();
    for document in scope {
        let side = if document.pack.is_none() {
            &mut project
        } else {
            &mut packs
        };
        for (name, value) in entries(document) {
            side.entry(name).or_default().push((&document.file, value));
        }
    }
    for definitions in [&project, &packs] {
        for (name, places) in definitions {
            if places.len() < 2 {
                continue;
            }
            for (index, (file, _)) in places.iter().enumerate() {
                if findings.is_full() {
                    break;
                }
                let mut related = Vec::new();
                for (_, (other, _)) in places
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                {
                    if !findings.room(other.path.len()) {
                        break;
                    }
                    related.push(((*other).clone(), CallPath(Vec::new())));
                }
                findings.push(
                    errors,
                    LoadError::new(
                        LoadErrorCode::DuplicateName,
                        (*file).clone(),
                        format!("`{name}` is defined more than once"),
                    )
                    .with_entry(EntryRef::new(category, name.as_str()))
                    .with_related(related),
                );
            }
        }
    }
    let mut merged = BTreeMap::new();
    for (name, places) in packs.into_iter().chain(project) {
        let (file, value) = places[0];
        if !budget.spend(STEP + file.path.len() as u64) {
            let entry = EntryRef::new(category, name.as_str());
            let at = CallPath(Vec::new());
            return Err(budget.refusal(Work::Resolving, file, Some(&entry), &at));
        }
        merged.insert(
            name.clone(),
            Defined {
                file: file.clone(),
                value: value.clone(),
            },
        );
    }
    Ok(merged)
}

fn merge(
    scope: &[&ParsedDocument],
    budget: &mut Budget,
    findings: &mut Findings,
    errors: &mut Vec<LoadError>,
) -> Result<Namespace, Option<LoadError>> {
    Ok(Namespace {
        agents: merge_category(
            scope,
            EntryCategory::Agent,
            |d| &d.agents,
            budget,
            findings,
            errors,
        )?,
        kinds: merge_category(
            scope,
            EntryCategory::Kind,
            |d| &d.kinds,
            budget,
            findings,
            errors,
        )?,
        actions: merge_category(
            scope,
            EntryCategory::Action,
            |d| &d.actions,
            budget,
            findings,
            errors,
        )?,
        pipelines: merge_category(
            scope,
            EntryCategory::Pipeline,
            |d| &d.pipelines,
            budget,
            findings,
            errors,
        )?,
    })
}

/// Resolves each agent action's `impl.agent` against the namespace's agents.
fn resolve_agents(document: &ParsedDocument, namespace: &Namespace, errors: &mut Vec<LoadError>) {
    for (name, action) in &document.actions {
        if let ActionImpl::Agent { agent, .. } = &action.impl_
            && !namespace.agents.contains_key(agent)
        {
            errors.push(
                LoadError::new(
                    LoadErrorCode::MissingName,
                    document.file.clone(),
                    format!("no agent is named `{agent}`"),
                )
                .with_entry(EntryRef::new(EntryCategory::Action, name.as_str())),
            );
        }
    }
}

/// Resolves every file reference: a pack reference against the one imported version of that
/// pack's listing, a local reference against the listing of the document's own origin.
fn resolve_files(
    ir: &Ir,
    document: &ParsedDocument,
    imported: &BTreeSet<usize>,
    errors: &mut Vec<LoadError>,
) {
    let mut references: Vec<(EntryRef, &FileRef)> = Vec::new();
    for (name, agent) in &document.agents {
        let entry = EntryRef::new(EntryCategory::Agent, name.as_str());
        references.extend(agent.fragments.iter().map(|r| (entry.clone(), r)));
    }
    for (name, action) in &document.actions {
        if let ActionImpl::Agent { fragments, .. } = &action.impl_ {
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            references.extend(fragments.iter().map(|r| (entry.clone(), r)));
        }
    }
    for (name, kind) in &document.kinds {
        let entry = EntryRef::new(EntryCategory::Kind, name.as_str());
        let schema = match &kind.frontmatter {
            Some(FrontmatterDecl::Schema(schema)) => Some(schema),
            _ => None,
        };
        let positions = [kind.template.as_ref(), kind.instructions.as_ref(), schema];
        references.extend(positions.into_iter().flatten().map(|r| (entry.clone(), r)));
    }
    let own_listing = match document.pack {
        None => &ir.input.project.listing,
        Some(pack) => &ir.input.packs[pack].listing,
    };
    for (entry, reference) in references {
        let (listing, origin, path) = match reference {
            FileRef::Local(local) => (own_listing, &document.file.origin, local.as_str()),
            FileRef::Pack(pack) => {
                let given = ir.packs.iter().find(|given| {
                    imported.contains(&given.input)
                        && given.owner.as_str() == pack.owner
                        && given.manifest.name.as_str() == pack.pack
                });
                let Some(given) = given else {
                    errors.push(
                        LoadError::new(
                            LoadErrorCode::MissingPack,
                            document.file.clone(),
                            format!("no imported pipeline pack holds `{reference}`"),
                        )
                        .with_entry(entry),
                    );
                    continue;
                };
                (
                    &ir.input.packs[given.input].listing,
                    &given.file.origin,
                    pack.path.as_str(),
                )
            }
        };
        if !listing.contains_key(path) {
            let missing = SourceFile {
                origin: origin.clone(),
                path: path.to_owned(),
            };
            errors.push(
                LoadError::new(
                    LoadErrorCode::MissingFile,
                    document.file.clone(),
                    format!("`{reference}` is not in the listing"),
                )
                .with_entry(entry)
                .with_related(vec![(missing, CallPath(Vec::new()))]),
            );
        }
    }
}

/// A pipeline or an action to walk: its name, its definition and the file that holds it.
pub(super) type Holder<'a, T> = (&'a Name, &'a T, &'a SourceFile);

/// The pipelines and actions of `document`, as [`visit_sites`] walks them.
fn holders(
    document: &ParsedDocument,
) -> (
    impl Iterator<Item = Holder<'_, Pipeline>>,
    impl Iterator<Item = Holder<'_, Action>>,
) {
    let file = &document.file;
    (
        document.pipelines.iter().map(move |(n, p)| (n, p, file)),
        document.actions.iter().map(move |(n, a)| (n, a, file)),
    )
}

/// Calls `visit` with every call site of `pipelines` and `actions`, the file and entry that hold
/// it, and its call path: the holding entry's name, then the call-site names (`as:`, else `call`)
/// down to the site.
pub(super) fn visit_sites<'a>(
    pipelines: impl IntoIterator<Item = Holder<'a, Pipeline>>,
    actions: impl IntoIterator<Item = Holder<'a, Action>>,
    visit: &mut impl FnMut(&SourceFile, &EntryRef, &CallPath, &'a CallSite),
) {
    for (name, pipeline, file) in pipelines {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let root = CallPath(vec![name.clone()]);
        for site in &pipeline.calls {
            visit_site(file, &entry, &root, site, visit);
        }
        if let Some(limit) = &pipeline.trigger.limit {
            visit_chain(file, &entry, &root, &limit.exceeded, visit);
        }
    }
    for (name, action, file) in actions {
        let entry = EntryRef::new(EntryCategory::Action, name.as_str());
        let root = CallPath(vec![name.clone()]);
        if let ActionImpl::Sequence { calls } = &action.impl_ {
            for site in calls {
                visit_site(file, &entry, &root, site, visit);
            }
        }
        for chain in action_chains(action) {
            visit_chain(file, &entry, &root, chain, visit);
        }
    }
}

/// Calls `visit` with every call site of `chain`, under `prefix`.
fn visit_chain<'a>(
    file: &SourceFile,
    entry: &EntryRef,
    prefix: &CallPath,
    chain: &'a Chain,
    visit: &mut impl FnMut(&SourceFile, &EntryRef, &CallPath, &'a CallSite),
) {
    for link in &chain.0 {
        if let ChainEntry::Call(site) = link {
            visit_site(file, entry, prefix, site, visit);
        }
    }
}

/// Calls `visit` with `site` and every call site of its chains, under `prefix`.
fn visit_site<'a>(
    file: &SourceFile,
    entry: &EntryRef,
    prefix: &CallPath,
    site: &'a CallSite,
    visit: &mut impl FnMut(&SourceFile, &EntryRef, &CallPath, &'a CallSite),
) {
    let path = child_path(prefix, site);
    visit(file, entry, &path, site);
    for chain in site_chains(site) {
        visit_chain(file, entry, &path, chain, visit);
    }
}

/// The chains a call site holds: its outcome map, its status handlers, its `rounds` exceeded
/// chains, its timeout steps and its hooks.
pub(super) fn site_chains(site: &CallSite) -> impl Iterator<Item = &Chain> {
    site.outcome
        .values()
        .chain(site.on_status.values())
        .chain(site.rounds.iter().map(|rounds| &rounds.exceeded))
        .chain(site.timeouts.iter().map(|step| &step.then))
        .chain([&site.before, &site.after])
}

/// The chains an action holds: its outcome map, its status handlers, its hooks and `rewind`.
pub(super) fn action_chains(action: &Action) -> impl Iterator<Item = &Chain> {
    action
        .outcome
        .values()
        .chain(action.on_status.values())
        .chain([&action.before, &action.after, &action.rewind])
}

/// `prefix`, then `site`'s name.
pub(super) fn child_path(prefix: &CallPath, site: &CallSite) -> CallPath {
    let mut path = prefix.clone();
    path.0.push(site_name(site).clone());
    path
}

/// A call site's name in its call list: its `as:`, else its `call`.
pub(crate) fn site_name(site: &CallSite) -> &Name {
    site.as_.as_ref().unwrap_or(&site.call)
}

/// What `name` calls: a namespace action, else a built-in action.
fn target(namespace: &Namespace, name: &str) -> Option<Target> {
    let defined = Name::parse(name)
        .ok()
        .and_then(|name| namespace.actions.get(&name));
    match defined {
        Some(defined) => Some(Target::Defined(defined.file.clone())),
        None if BUILTIN_ACTIONS.contains(&name) => Some(Target::Builtin),
        None => None,
    }
}

/// Resolves every call site's call, and each literal value of a `{ type: action }` parameter of
/// a namespace action it calls. Each record pays a step, the size of its call path and the
/// lengths of the file paths it holds before it is kept.
fn resolve_calls(
    document: &ParsedDocument,
    namespace: &Namespace,
    budget: &mut Budget,
    calls: &mut Vec<ResolvedCall>,
    errors: &mut Vec<LoadError>,
) -> Result<(), Option<LoadError>> {
    let file = &document.file;
    let (pipelines, actions) = holders(document);
    let mut refused = None;
    visit_sites(pipelines, actions, &mut |_, entry, path, site| {
        if budget.is_spent() {
            return;
        }
        let mut called = vec![site.call.to_string()];
        if let Some(defined) = namespace.actions.get(&site.call) {
            for (param, value) in &site.params {
                if let (Some(ParamDecl::Action { .. }), ParamArg::Text(ParamValue::Value(value))) =
                    (defined.value.params.get(param), value)
                {
                    called.push(value.clone());
                }
            }
        }
        for name in called {
            let resolved = target(namespace, &name).zip(Name::parse(&name).ok());
            match resolved {
                Some((target, call)) => {
                    let held = match &target {
                        Target::Defined(defined) => defined.path.len(),
                        Target::Builtin => 0,
                    };
                    let price = STEP + size(path) + (file.path.len() + held) as u64;
                    if !budget.spend(price) {
                        refused = budget.refusal(Work::Resolving, file, Some(entry), path);
                        return;
                    }
                    calls.push(ResolvedCall {
                        file: file.clone(),
                        entry: entry.clone(),
                        call_path: path.clone(),
                        call,
                        target,
                    })
                }
                None => errors.push(
                    LoadError::new(
                        LoadErrorCode::MissingName,
                        file.clone(),
                        format!("no action is named `{name}`"),
                    )
                    .with_entry(entry.clone())
                    .with_call_path(path.clone()),
                ),
            }
        }
    });
    if budget.is_spent() {
        return Err(refused);
    }
    Ok(())
}
