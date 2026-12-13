---
title: Glossary
description: The terms that semdiff's docs and code use, each with one meaning.
page_type: reference
weight: 60
---

# Glossary

Use these terms with these meanings. When a page introduces a new term, add it here.

| Term | Meaning | Not |
|------|---------|-----|
| block | The rows that semdiff shows for one entity, under its heading. | hunk, section |
| breadcrumb | The names that lead to an entity, such as `Cart › addItem`. | path |
| change unit | The smallest piece that semdiff stages: a changed statement, key, item or paragraph. | hunk, chunk |
| collapse | Show an entity as its heading only. | fold, hide |
| consumer | An entity that uses another one. | caller (unless it calls), dependent (except in JSON) |
| context | Unchanged lines shown around a change. | |
| emphasis | The background of changed words inside a line. | highlight (in settings) |
| entity | A named piece of a file: a function, class, method, key, item or section. | symbol, node |
| fixture | A pair of folders with the files before and after a change. | example |
| line diff | The fallback that compares a file line by line, without entities. | raw diff |
| module entity | The synthetic entity that owns text outside every other entity. | imports |
| move | A change of an entity's order or parent within a file. | |
| pair | An old entity and the new one it became. | match |
| possible consumer | A mention of a name that semdiff can't resolve to an entity. | |
| record | An invisible mark on a row that tells another program what the row shows. | |
| row | One line of semdiff's output. | line (a line is in a file) |
