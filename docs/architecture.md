---
title: Architecture
description: How semdiff turns two versions of a file into an entity diff, a staged change and a list of consumers, and why it works that way.
page_type: concept
weight: 100
---

# Architecture

semdiff turns two versions of a file into a report of the entities that changed. The report becomes text, JSON or a staged change:

```mermaid
flowchart LR
  input[Input] --> extract[Parse and extract] --> pair[Pair] --> diff[Token diff] --> report[Report]
  report --> json[JSON]
  report --> render[Text]
  diff --> staging[Stage plan]
  staging --> render
  staging --> patch[Patch]
  staging --> index[Index]
  impact[Impact graph] -- cached counts --> render
```

Paths below are in `crates/semdiff-core/src`, unless they or their section name another crate.

## Crates

semdiff is a set of libraries with a thin command line on top, so tests reach almost everything without starting a process. Each arrow points to a crate that the first one uses. The diagram leaves out an arrow that a longer path already implies:

```mermaid
flowchart TD
  cli[semdiff] --> render[semdiff-render] --> core[semdiff-core]
  cli --> impact[semdiff-impact] --> core
  core --> staging[semdiff-staging] --> api[semdiff-lang-api]
  cli --> languages[semdiff-languages] --> plugins[semdiff-lang-name] --> api
```

- `semdiff` reads the arguments and the config file.
- `semdiff-render` turns reports into text.
- `semdiff-impact` finds consumers.
- `semdiff-core` reads git, builds the report and writes the index.
- `semdiff-staging` pairs the entities of two versions and plans the edits between them.
- [Language plugins](#language-plugins) covers `semdiff-languages`, the crate of each language and `semdiff-lang-api`.

An edit rebuilds only the crates above it. The renderer and the graph of consumers don't know each other, and nothing but the command line and the tests knows which languages exist.

## Input

`git.rs` reads changes through [gitoxide](https://github.com/GitoxideLabs/gitoxide), the `gix` crate. It covers the working tree, the index, commits and ranges. `integration.rs` of `semdiff-render` covers callers that bring their own input: git's external diff arguments, a unified diff on stdin, or two texts as JSON. Each ends up as the same pair of texts with a path.

`languages.rs` then picks a language from `.gitattributes` or the file extension. A file without a language goes straight to the renderer as a line diff.

## Extraction

[tree-sitter](https://tree-sitter.github.io) parses both versions. `crates/tree-sitter` holds a fork of its runtime, which flattens each tree into an array in one pass; the grammars are upstream's. Where a grammar can't read all of its language, the plugin gives it a text of the same length to parse instead, as C++ does for macros. `extract.rs` of `semdiff-lang-api` walks each tree and collects **entities**: the functions, classes, keys or sections that the language plugin recognises. Each gets an ID, a name, a parent, a range of text and a hash of its structure. The hash ignores the entity's own name, so a renamed entity keeps it.

Text outside every entity, such as imports, belongs to one synthetic entity for the file, called `module` in code. Every changed line therefore has an owner, which staging depends on.

A parse stops after 500 ms, and the file becomes a line diff. Files that take this long are rare, because the limit is several times what a clean file of 50,000 lines needs.

## Pairing

`pairing.rs` of `semdiff-staging` decides which old entity became which new one:

1. Entities with the same parent, kind and name pair first. When several share a name, those in the same block on both sides, such as `if (ready) {`, pair first, even when they changed. The rest pair in order.
2. Among the rest, an old and a new entity pair as a rename when they have the same structure or share at least half their content. A renamed class pairs before its members do, so they stay with it even when something else has the same name.
3. Some names hold a signature, such as Swift's `add(item:)`. An old and a new entity pair as a rename when they are the only unpaired ones of their parent, kind and base name (`add`).
4. Entities whose order changed among their siblings, or whose parent changed, count as moved. semdiff marks the smallest set of moves that explains the new order.

Configuration files and Markdown pair from the top down. An entry pairs only inside its parent, because `name` under one key has nothing to do with `name` under another. List items pair by content before position, so inserting an item at the front doesn't change the rest.

semdiff finds moves within one file only.

## Token diff

`token_diff.rs` of `semdiff-staging` compares the leaves of the two syntax trees inside each pair, with a patience diff. When a pair has the same text and syntax tree on both sides, semdiff skips the diff and never collects its leaves. A small change to a large file reads few of them. Comparing tokens instead of characters keeps a highlight from starting in the middle of a word. semdiff first splits strings, comments and prose into words, so an edit inside a message marks only the words that changed.

Whitespace is not a token, which is how semdiff recognises a change in formatting. There are two exceptions. In Python, the first token of a statement carries its indentation depth. In HTML, the whitespace that shows on the page is a token.

The language plugin can mark a list as unordered, such as JSX attributes or imports. Its items then match by name.

semdiff doesn't search for the smallest edit between whole syntax trees. Pairing entities first gives most of the benefit, in less time and with results that are easier to predict.

## Report

`diff.rs` runs these steps and builds the report in `report.rs`. `--json` prints that report. It leaves out a class whose only changes are inside its methods, because each method has its own entry.

## Rendering

`render.rs` of `semdiff-render` turns the report into text. It does no input or output, which makes its results reproducible in snapshot tests. [Rendering rules](contributing/rendering.md) defines what it draws. Inside `render/`, `align.rs` and `replace.rs` decide which lines share a row, `window.rs` folds what didn't change, `paint.rs` adds the colours and `records.rs` the records below.

For programs that stage from the rendered text, it adds an invisible record to each row that says which lines, entity and change unit the row shows. [Row records](contributing/row-records.md) describes the format.

## Staging

`plan.rs` of `semdiff-staging` aligns the two versions by entity and statement, and turns the differences into independent edits. Each edit belongs to one entity, and the edits of an entity are its change units. The report uses this plan too, to leave out entities that have nothing to stage. Inside `plan/`, `side_tree.rs` reads one version, `builder.rs` turns the two into edits, `compose.rs` writes the text that a set of edits gives and `warnings.rs` finds what that set could break.

To stage, `patch.rs` of `semdiff-core` applies the chosen edits to the old text and writes the result into the index through gix, after checking that the index still holds the old text. A patch is that result diffed against the old text. Building the text has two benefits over filtering git's hunks:

- A hunk can match the closing brace of one function with that of another. Edits follow the syntax, so a patch for one function never carries the brace of its neighbour.
- semdiff can check the result. Applying no edits has to give the old file and applying all of them the new one, or semdiff refuses to stage the file by entity.

The plan also finds names that one unit introduces and another uses, which become [warnings](staging.md#warnings).

## Consumers

This is `semdiff-impact`. `graph.rs` builds a graph of the working tree, or of the last commit of a range, with an edge from each entity to each entity that it uses. It resolves a use through the file's declarations, its imports, declared types and module paths. It never links two entities only because they share a name.

A name that holds a signature, such as Swift's `add(item:count:)`, is also found by its base name. A call that spells `add(item:)` uses the functions called `add` of the type it reaches, when none has its full name. C# puts parameter types in the name instead, so its calls record how many arguments they pass, and `graph.rs` keeps the overloads that take that many.

Names are kept by the scope they are declared in. That is a file, or a directory in Go, and the plugin can list kinds of entity that are scopes too, such as an inline module in Rust or a `namespace` in TypeScript. A path is followed from scope to scope through what each declares and re-exports. The plugin only says where a path starts: `LanguageGraph::anchor` for one relative to its scope, such as `super::cart`, and `resolve_module` for one that names a file. A path from the root of a crate whose root file the plugin can't tell starts at the outermost module that leads to the file. What a scope imports for itself is visible in it and in the scopes inside it, as `use super::*` relies on, and an imported name hides one that a glob brings in. The plugin also says whether a scope sees the names declared around it (`sees_outer_scopes`). A TypeScript namespace does, so a name in one means the nearest declaration outwards. A Rust module does not.

In a language of namespaces, an import opens a namespace and names no file. `graph.rs` then indexes declarations by their full path, `Shop.Billing.Cart`, and looks a name up from the innermost type or namespace outwards, then in what the file opens. Project files can open namespaces for the files below them, so the plugin reads them as manifests.

C++ uses the same index, but a file sees only what it includes. `graph.rs` follows the includes of each file and drops the declarations that they don't reach. A prototype it does reach brings in the definition. A method defined outside its class counts as a member of that class.

Never linking by a shared name alone means some real uses have no edge. `completeness.rs` covers the gap: it scans for every mention of the base name, and reports the ones that no edge explains as possible callers. It leaves out those the graph knows to mean something else. The first are locals: each language lists in a `Scoping` the syntax in which a name it binds surely holds, and any other use of the name stays possible. The second are bare names that lead to another entity, unless the file has the name from two places. An answer is either complete or says what is missing.

`semdiff_impact.rs` combines the two into a report. For a deleted entity, which those files no longer have, it matches by name instead.

`file_order.rs` uses the graph for `--order=dependency`. It counts which changed files use the changed entities of each file, directly or through other code, and puts the highest count first.

`source_tree.rs` chooses and reads the files of the graph, so the rest doesn't know whether they come from disk or from a commit. The `.gitattributes` that choose languages are always the working tree's, as in a diff.

The completeness scan and the dependents query began as ports from [sem](https://github.com/Ataraxy-Labs/sem) by Ataraxy Labs, the project that inspired semdiff. `crates/semdiff-impact/third-party` holds its licences.

## Caches

Building the graph can take longer than anyone wants to wait for a diff, so a render only reads counts from a cache. When the cache has none for the current state, the render starts `semdiff impact --warm` in the background and carries on.

The caches belong to `semdiff-impact` and live in `.git/semdiff`. The worktrees of a repository share the first two:

- **Counts**, in `impact_cache.rs`, keyed by the commit, the state of every changed file, and a hash of the source that decides the counts, so another build of semdiff may count again.
- **Analysis**, in `analysis_cache.rs`, with the entities and references of each file, keyed by its content. Each entry has a checksum, and a file whose entry is damaged is analysed again. The names of its files hold a hash of the source that decides the analysis, so another build of semdiff or of a language starts afresh. After an edit, semdiff parses only the changed files again.
- **Changed files**, in `changed_files.rs`, with the paths `git status` lists, which the key of the counts needs. A worktree keeps its own, in its own git directory. semdiff asks git again once a tracked file, a directory, an ignore file, the paths the index tracks or `HEAD` changes, or when another build of semdiff wrote the list. Staging and unstaging keep the list: they don't change what differs between `HEAD` and the working tree.

A damaged cache file counts as missing, and never changes an answer.

## Language plugins

Each language is a crate, `semdiff-lang-<name>`. What it gives semdiff has three parts, all defined in `semdiff-lang-api`:

- `LanguageInfo` holds the facts, such as its name, extensions and kinds of comment.
- `LanguagePlugin` is the code that finds its entities, tokens and statements.
- `LanguageGraph` is what the graph of consumers asks. A configuration format has none.

`semdiff-lang-api` also has the parts that plugins share: the syntax tree, the entity extractor and the token walk. `semdiff-languages` lists the languages of a build, each behind its own Cargo feature, and only the command line and the tests depend on it. `semdiff-core` knows only the traits, so editing a language doesn't rebuild it.

The libraries never name a language. When a language needs special treatment, `LanguageInfo` gets a field or a trait gets a method, with a default that suits most languages. [Add a language](contributing/adding-a-language.md) lists the steps.

## Limits

- Moves between files appear as a deletion and an addition.
- The graph infers no types. It follows declared types, and the return types of functions and methods.
- The graph doesn't read dependencies outside the repository.
- A syntax error rules out staging the entities it touches by entity. One that changed, or that only one version has, rules out the whole file. See [Syntax errors](staging.md#syntax-errors).
