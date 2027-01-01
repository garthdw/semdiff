---
title: JSON output
description: The fields of the three JSON reports that semdiff prints for scripts and editors.
page_type: reference
weight: 80
---

# JSON output

semdiff prints three reports. Each has a `schemaVersion`, currently `1`, which changes when a field changes its meaning or goes away. New fields can appear without a new version, so ignore fields you don't know.

| Report | Command |
|--------|---------|
| [Diff report](#diff-report) | `semdiff --json` |
| [Entities report](#entities-report) | `semdiff entities --json` |
| [Impact report](#impact-report) | `semdiff impact --json` |

A `?` after a field name means that semdiff leaves the field out when it doesn't apply. Lines count from 1, and bytes and columns count from 0. A range of lines includes its last line. A range of bytes stops before its last byte.

For a file in the working tree, bytes count in the text that git would store. They differ from the bytes on disk when git converts the file, such as from CRLF to LF. Lines stay the same, unless a clean filter adds or removes some.

## Entity IDs

An ID such as `src/cart.ts::class::Cart::addItem` names an entity in all three reports. It holds the path, the kind of the outermost entity and the names down to the entity itself. When two entities would get the same ID, each gets a number, such as `#1`. The numbers count by position, so a later entity can take the number of a deleted one. The deleted one then has a minus in front of its number, such as `#-1`.

Treat an ID as opaque text: names can contain `::` themselves. To show where an entity is, use `breadcrumb`.

## Diff report

The report has a list of `files`, and `unmerged?`, the paths with merge conflicts. Each file has:

| Field | Description |
|-------|-------------|
| `path`, `oldPath?` | The path, and the earlier path of a renamed file. |
| `status` | `added`, `deleted`, `modified` or `renamed`. |
| `binary` | Whether the file has no text to compare. |
| `supported` | Whether semdiff could find entities. When `false`, `entities` is empty. |
| `language?` | The name of the language, as in [Languages](languages.md). |
| `parseErrors?` | `true` when the file has a syntax error. |
| `parseTimedOut?` | `true` when the file took too long to parse. |
| `minified?` | `true` for a minified file. |
| `entities` | The changed entities. |

Each entity has:

| Field | Description |
|-------|-------------|
| `id`, `oldId?` | The ID, and the earlier ID if it changed. |
| `kind` | The kind, such as `function`, `method` or `class`. Code outside any entity has the kind `module`. |
| `change` | The main change: `added`, `deleted`, `modified`, `renamed`, `moved` or `formattingOnly`. |
| `renamed`, `moved`, `formattingOnly`, `reordered?` | Each change that applies, as an entity can be both renamed and moved. |
| `parseError?` | `true` when the entity has a syntax error. `changedTokens` is then empty. |
| `breadcrumb`, `oldBreadcrumb?` | The path, the names of the parents and the name of the entity. |
| `oldSpan?`, `newSpan?` | The entity's place in each version: `startLine`, `endLine`, `startByte` and `endByte`. |
| `changedTokens` | The changed pieces of text in `old` and `new`, each with `startByte`, `endByte`, `startLine`, `startColumn`, `endLine` and `endColumn`. |

## Entities report

Each file in `files` has `path`, `oldPath?` and `status` as before, and:

| Field | Description |
|-------|-------------|
| `stageable` | Whether `semdiff stage` works on this file. |
| `warnings` | Why the file isn't stageable, or that `semdiff stage` refuses the entities that syntax errors touch. |
| `entities` | The changed entities. |

Each entity has `id`, `kind`, `change`, `breadcrumb`, `oldSpan?` and `newSpan?` as before, and:

| Field | Description |
|-------|-------------|
| `lines` | The lines that changed in the entity, as pairs of `old?` and `new?`. They are git's, unless git matches one end of a change with a copy elsewhere. |
| `units` | The [change units](staging.md#change-units). The list is empty when the entity stages as a whole. |
| `warnings` | The entity's [warnings](staging.md#warnings). |

Each unit has:

| Field | Description |
|-------|-------------|
| `index` | The number to pass to `semdiff stage --unit`. |
| `kind` | `header` for a signature, or `statements`. |
| `oldLines?`, `newLines?` | The `startLine` and `endLine` in each version. |
| `statementKinds` | The kinds of statement, as tree-sitter names them. |

Each warning has:

| Field | Description |
|-------|-------------|
| `kind` | `usesIntroduced`, `removesStillUsed`, `syntaxError` or `unstageable`. |
| `message` | The warning as text. |
| `identifier?` | The name that the warning is about. |
| `unit?` | The unit that the warning is about. |
| `relatedUnit?`, `relatedEntity?` | The unit it depends on, and that unit's entity when it is another one. |

## Impact report

`semdiff impact --entity` prints one report. `semdiff impact --diff` prints a list of `reports`, and `failures?` with the `id` and `error` of each entity it couldn't report on.

| Field | Description |
|-------|-------------|
| `entity` | The `id`, `name`, `kind`, `breadcrumb` and `file` of the entity you asked about. |
| `basis` | `graph` when semdiff resolved each use, or `textual` when it matched a deleted entity by name. |
| `depth` | The depth you asked for. |
| `complete` | Whether semdiff accounted for every mention of the name. |
| `incompleteReasons` | Why not, each with a `code` and a `detail`. |
| `dependents` | The consumers, nearest first. |
| `tests` | The tests that reach the entity, at any depth. |
| `possibleCallers` | The places that might use the entity. |

Each consumer and test has `id`, `name`, `kind`, `breadcrumb`, `file`, `line` and `endLine`. A consumer also has its `depth`. A test has `direct`, which is `true` when it uses the entity itself.

Each possible caller has `name`, `kind`, `file`, `line` and `sites`. A site is one mention of the name, with its `kind` and `line`.

| Reason code | Meaning |
|-------------|---------|
| `alias` | The code gives the entity another name. |
| `unresolved_calls` | A call uses the name, and semdiff can't tell what it refers to. |
| `untyped_member_calls` | A call uses a method with this name on an object of unknown type. |
| `value_refs` | The code passes the name as a value, such as a callback. |
| `string_keys` | The name appears as a string. |
| `dynamic_getattr` | Python code looks up attributes by a name it builds. |
| `attribute` | The entity is a Python property, which code reads instead of calling. |
| `registered` | A decorator registers the entity with a framework, such as a web route or a test fixture. |
| `dispatch` | A decorator lets a dispatcher choose the entity at run time. |
| `constructor` | Creating the class calls the method without naming it. |
| `name_search` | The language is one where semdiff also searches by name, such as Lua. |
| `textual` | The entity no longer exists, so semdiff matched it by name. |
| `not_checked` | semdiff didn't check for other mentions. |
