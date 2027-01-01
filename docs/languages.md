---
title: Languages
description: The languages semdiff supports, what counts as an entity in each, and their known limits.
page_type: reference
weight: 90
---

# Languages

| Language | Name | Files | Consumers |
|----------|------|-------|-----------|
| TypeScript | `typescript`, `tsx` | `.ts`, `.mts`, `.cts`, `.tsx` | yes |
| JavaScript | `javascript`, `flow` | `.js`, `.jsx`, `.mjs`, `.cjs` | yes |
| Rust | `rust` | `.rs` | yes |
| Go | `go` | `.go` | yes |
| Python | `python` | `.py`, `.pyi` | yes |
| Lua | `lua` | `.lua` | by name |
| Swift | `swift` | `.swift` | yes |
| C# | `csharp` | `.cs` | yes |
| C++ | `cpp` | `.cpp`, `.cc`, `.cxx`, `.c`, `.h`, `.hpp`, `.hh`, `.hxx`, `.ipp`, `.tpp`, `.inl` | yes |
| WGSL | `wgsl` | `.wgsl`, `.wesl` | no |
| Shell | `shell` | `.sh`, `.bash` | by name |
| Just | `just` | `justfile`, `.justfile`, `.just` | no |
| Make | `make` | `Makefile`, `GNUmakefile`, `.mk`, `.mak`, `.make` | no |
| Dockerfile | `dockerfile` | `Dockerfile`, `Containerfile`, either with an ending such as `Dockerfile.dev`, `.dockerfile`, `.containerfile` | no |
| HTML | `html` | `.html`, `.htm` | no |
| JSON | `json` | `.json`, `.jsonc` | no |
| YAML | `yaml` | `.yml`, `.yaml` | no |
| TOML | `toml` | `.toml` | no |
| CSS | `css` | `.css` | no |
| Markdown | `markdown` | `.md`, `.markdown` | no |

Use the name in the [config file](configuration.md#languages) and in [`.gitattributes`](configuration.md#choosing-a-files-language). Case doesn't matter in a whole file name, such as `Justfile`. Any other file appears as a plain line diff.

In every language, comments directly above an entity belong to it, unless a blank line separates them. In code, a line comment behind the entity's last line, such as `}  // namespace shop`, belongs to it too.

## TypeScript and JavaScript

- Functions, classes, methods, interfaces, types and enums are entities. So are functions stored in variables or in objects, and tests written with `describe`, `it` and `test`.
- The order of JSX attributes, destructured properties, object keys, imports and exports has no effect, so a pure reorder shows as `reordered`. Order does count in a list with a spread such as `{...rest}`.
- semdiff ignores line breaks and indentation around JSX text. [JSX elements](reading-a-diff.md#jsx-elements) shows a new wrapper and a new attribute.
- semdiff parses a JavaScript file with `@flow` in its first comment as `flow`. Types that only Flow has, such as `?T`, are still syntax errors.

## Rust

- Functions, types, traits, modules, constants and macros are entities.
- A method appears as `Cart › total`. In a trait implementation it appears as `Display for Cart › fmt`.
- Attributes belong to the item below them.
- Functions marked `#[test]` are tests.

## Go

- A method appears under its type, as `Cart › Add`, even when the type is in another file.
- Each name in a `const ( … )` or `var ( … )` group is an entity. The fields of a struct are part of the struct.
- `Test`, `Benchmark`, `Example` and `Fuzz` functions in `_test.go` files are tests.
- A call through an interface can show as a possible consumer.

## Python

- Functions, classes and methods are entities, including nested ones. Decorators and docstrings belong to them.
- Constants and imports at the top level appear under `module`.
- Moving a statement in or out of a block is a change. Indenting a whole body by the same amount is formatting.
- Functions named `test_*` and methods of `unittest.TestCase` are tests.

## Lua

- A function stored in a table appears under that table. `function M.price()` is `M › price`, and `function M:total()` is `M › total`.
- Everything outside a named function appears under `module`, including `describe` and `it` blocks.
- semdiff also searches by name for consumers, so every count includes possible ones.
- A mention of the entity in a `*_spec.lua` or `*_test.lua` file counts as a test.

## Swift

- Classes, structs, enums, actors, protocols, extensions, functions, initialisers, subscripts, properties and type aliases are entities. Local variables are lines of their function.
- A function's name includes its argument labels, as Swift spells it: `add(item:)` and `add(contentsOf:)` are different functions. A change to a label is a rename. A function whose labels and body both changed still shows as renamed when no other function of its name is new or deleted.
- An extension takes the name of its type and conformances, such as `Cart: Codable`. A plain `extension Cart` is `Cart`.
- Attributes such as `@MainActor` belong to the declaration below them.
- `test*` methods of a class that inherits from `XCTestCase` directly, and functions marked `@Test`, are tests.
- The files of a SwiftPM target, in `Sources/<Target>` or `Tests/<Target>`, share their names without an import. So do the files of any other directory. `import Shop` brings in the target `Sources/Shop` of the nearest `Package.swift`, and `Shop.Cart` names the `Cart` of that target, not another target's.
- A call names its function by its labels. When no function has those labels, the call is a consumer of each function of that name, such as every `add`. That covers a call that leaves out a defaulted argument or ends in a closure.
- In a type, a name used without `self` is a consumer of the member of that name, unless a local variable has it.

The parser reads an operator written without spaces, such as `price*percent`, as part of a name.

## C#

- Namespaces, classes, structs, records, interfaces, enums, delegates, methods, constructors, finalisers, operators, properties, indexers, events and fields are entities. So are local functions. Local variables are lines of their method.
- A method's name includes the types of its parameters, such as `Add(Item, int)`, so overloads are different methods. A change to a parameter's type is a rename. A method whose parameters and body both changed still shows as renamed when no other method of its name is new or deleted.
- A field declaration with several names, such as `int x, y;`, is one entity, `x, y`.
- Changing `namespace Shop { … }` to `namespace Shop;` changes only the namespace. The new indentation of the types inside is formatting.
- Attributes belong to the declaration below them.
- Methods marked `[Fact]`, `[Theory]`, `[Test]`, `[TestCase]`, `[TestCaseSource]`, `[TestMethod]` or `[DataTestMethod]` are tests.
- semdiff looks a name up in the types and namespaces around it, then in the namespaces its file opens with `using`. A `global using`, and a `<Using>` in a `.csproj`, `Directory.Build.props` or `Directory.Build.targets`, open a namespace too.
- A call is a consumer of the overloads that take its number of arguments. When none does, such as a call that leaves out a default, it's a consumer of every overload.
- `new Cart(1)`, `new(1)`, `this(1)` and `base(1)` are consumers of the constructor. `cart[0]` is a consumer of the indexer.
- Each part of a `partial` class is an entity of its own file. The parts share their members and base types, so a use of the class is a consumer of every part.
- An extension method is a member of the type it extends.

C# has these limits:

- semdiff reads the first branch of an `#if` as code. Everything from `#else` or `#elif` to `#endif` is plain text, so a declaration there isn't an entity.
- All projects in the repository share their namespaces, and a `global using` applies to all of them. Two types with the same full name count as one.
- semdiff doesn't infer the types of lambda parameters, or of `new(…)` passed as an argument. Calls on them show as possible consumers.
- Code uses a namespace, an operator, an indexer or a finaliser without writing a name that semdiff can search for, so their answers are always incomplete.

## C++

- Namespaces, classes, structs, unions, enums, concepts, functions, methods, type aliases, macros with a value and variables outside functions are entities. A data member is a line of its class, and a local variable a line of its function.
- A function's name includes the types of its parameters, such as `add(const Item&, int)`, so overloads are different functions. A change to a parameter's type is a rename.
- A method defined outside its class keeps the class in its name, such as `Cart::total() const`.
- A declaration without a body is an entity when it declares a function. A forward declaration of a type is a line of what's around it.
- `template <…>` and `friend` belong to the declaration they start.
- Each `#include`, `#if` and `#endif` is a line of its own, so an include guard doesn't make a header one change.
- `TEST`, `TEST_F`, `TEST_P` and typed tests of GoogleTest, test cases of Boost, and `TEST_CASE` and `SCENARIO` of Catch2 and doctest are entities, named as `CartTest.Adds` or `adds items`.
- A name means what its file reaches through `#include`, directly or through other headers. semdiff looks it up in the classes and namespaces around it, then in the namespaces that a `using` opens.
- A use of a function declared in a header is a consumer of the declaration and of the definition, even though the file doesn't include the definition.
- A call is a consumer of the overloads that take its number of arguments. When none does, such as a call that leaves out a default, it's a consumer of every overload.
- A call through a base class is a consumer of the methods that override it.
- A file that includes nothing, such as an `.inl`, sees what the files that include it see.

C++ has these limits:

- semdiff doesn't read include paths from the build. It finds `#include "shop/cart.h"` next to the file, or as the end of a path in the repository. When several files fit, or none does, uses of what it declares show as possible consumers.
- semdiff doesn't work out the type of an iterator, a lambda parameter, or what a container returns, such as `carts.front()`. Calls on them show as possible consumers. So do names in the value of a macro.
- semdiff finds the members of an `inline namespace` only by their full name.
- semdiff reads C as C++. A C file that uses a word of C++ as a name, such as `class` or `new`, has syntax errors, and so has an Objective-C header.
- The parser doesn't expand macros. semdiff looks past the common ones when their names are in capitals: `class SHOP_API Cart`, `SHOP_API int total();`, `Q_OBJECT` and other macros on a line of their own, and `extern "C"` inside `#ifdef __cplusplus`. Other macros that aren't valid C++ by themselves are syntax errors.
- An `#if` whose branches open different braces is a syntax error.

## WGSL

- Functions, structs, type aliases, constants, overrides and module variables, such as `var<uniform>`, are entities. A member is a line of its struct, and a local variable a line of its function.
- Attributes such as `@fragment` and `@group(0)` belong to the declaration or statement they start.
- Imports, directives such as `enable f16;`, and `const_assert` appear under `module`.
- semdiff reads the extensions of [WESL](https://wesl-lang.dev), such as `import` and `@if`, and the preprocessor lines of Bevy, such as `#import` and `#ifdef`. Declarations in every branch are entities. When two have the same name, semdiff matches them by content first, then by order.

WGSL has these limits:

- semdiff doesn't look for consumers, because the program that loads a shader decides which files belong together.
- Placeholders that a program fills in, such as `{{type}}`, and the strings of `debugPrintf` are syntax errors.

## Shell

- Functions are entities, written either as `build() { … }` or as `function build { … }`.
- Everything outside a function appears under `module`, which is often most of a script.
- Whitespace inside quotes and heredocs counts as a change, including the indentation of a heredoc's lines. A heredoc opened with `<<-` drops its leading tabs, so they're formatting.
- A function body on one line stages as a whole.
- A command can name a function, an alias or a program, so semdiff finds consumers by name. A file read with `source` or `.` lends its functions to the script that reads it, when the script spells out its path after any variables, such as `"$(dirname "$0")/lib.sh"`.

Shell has these limits:

- Zsh isn't supported, because the parser doesn't read much of its syntax.
- A script with an extension other than `.sh` or `.bash`, such as `.cgi`, needs [`.gitattributes`](configuration.md#choosing-a-files-language) to name its language. One without an extension takes its language from its `#!` line.

## Just

- Recipes, aliases and variables are entities, including variables with `export`. Attributes such as `[private]` belong to the recipe below them.
- Settings, imports and modules appear under `top level`.
- You can stage each command of a recipe by itself. Lines joined by `\` are one command.
- In a recipe that is a script, with a `#!` line or the `[script]` attribute, a change to the indentation of a line counts, because it can change what Python does. Indenting the whole script by the same amount is formatting.

The commands themselves are text, so semdiff doesn't find the functions or variables of a script inside a recipe.

## Make

- Rules are entities, named by their targets, such as `cart.o price.o`. So are variables, including those set with `define`, `export` or `override`. A variable of one target appears as `debug: CFLAGS`.
- Rules and variables inside `ifeq`, `ifdef` and other conditionals are entities too. The lines of the conditional itself appear under `top level`, unless it's inside a recipe.
- When several rules or variables have the same name, such as `.PHONY` or `CFLAGS +=`, semdiff matches them by content first, then by order.
- You can stage each command of a rule by itself, unless the first one is on the line of the targets, as in `all: ; echo done`.
- Order counts, because a later assignment overrides an earlier one and the first rule is the default. A rule or variable that moved shows what is now above it.

Make has these limits:

- The parser doesn't read some valid syntax, such as `test: export DEBUG = 1`, a variable with the name of a function such as `$(file)`, or a `.RECIPEPREFIX` other than a tab. You can only stage an affected part by line or by hunk.
- Makefile templates, such as `Makefile.am` and `Makefile.in`, aren't supported. Name their language in [`.gitattributes`](configuration.md#choosing-a-files-language) to try them.

## Dockerfile

- Each stage is an entity, from its `FROM` to the next one. It takes the name after `AS`, or else its image without the tag, so a new version of the image isn't a rename.
- Everything above the first `FROM` appears under `top level`, and so does a comment after the last instruction of a stage, unless it's directly above the next `FROM`.
- You can stage each instruction of a stage by itself. A `RUN` is one instruction, however many commands it joins with `&&`.
- Breaking a line with `\` between two words is formatting.
- The indentation of a heredoc's lines counts as a change, unless `<<-` drops it.
- Order counts, because the last stage is the default and a stage can only use those above it. A stage that moved shows what is now above it.
- When several stages have the same name, such as two that start `FROM alpine`, semdiff matches them by content first, then by order.

Dockerfiles have these limits:

- The commands of a `RUN` are text, and semdiff doesn't look for the uses of a stage, such as `COPY --from=build`.
- An ending that is the extension of another language names that language, so `Dockerfile.go` is Go. Name the language in [`.gitattributes`](configuration.md#choosing-a-files-language) to change that.
- Templates, such as `Dockerfile.j2`, aren't supported.
- The parser doesn't read some valid syntax, such as `${ARCH/amd64/x64}` outside a `RUN`. You can only stage an affected part by line or by hunk.

## HTML

- A block element with an `id` is an entity, named `div#offers`. So are custom elements and the elements that divide a page, such as `main`, `nav`, `form` and `section`.
- A section, article, aside, nav, form or dialog without an `id` takes the name in its `aria-label`, or the text of its own heading: `section "Opening hours"`. After an edit to that heading, it shows as renamed.
- Everything else appears under `page`.
- Attributes and text read as in [JSX](reading-a-diff.md#jsx-elements). The order of attributes has no effect, unless one repeats or the tag holds template code.
- A space or line break between two inline elements shows on the page, so losing one is a change. Between blocks it's formatting. In `pre` and `textarea` all whitespace counts.
- An element put around others, or around text, changes only its own two tags, even when it's an entity such as `main`. If it holds text of its own, the change appears under the entity around it, not as a new entity.
- The smallest part you can stage is an element on lines of its own, such as one `li`. Changed neighbours stage together, and so do the two tags of a new wrapper with the lines they indent.

HTML has these limits:

- Scripts and styles are plain text, and each `script` or `style` element stages as a whole.
- Template code such as `{{ name }}` is text too. A template with code that breaks the HTML, such as a quote inside a quoted attribute, has syntax errors.
- The order of class names counts as a change.
- A missing or misplaced end tag isn't always a syntax error, so the elements around it can appear nested in the wrong place.

## JSON and YAML

- Keys and list items are entities, named by their path: `jobs › test › steps[1]`.
- A list or object written on one line is a single value.
- Changed keys with the same parent share one heading.
- Commas between entries don't count as changes by themselves.

## TOML

- Each table is an entity with its full name, such as `tool.ruff`. Its keys are entities inside it.
- Tables in a `[[bin]]` list appear as `bin[0]` and `bin[1]`. semdiff matches them by content, so a new table at the front doesn't change the others.

## CSS

- Rules are entities, named by their selectors. So are at-rules with a block, such as `@media`, `@layer`, `@keyframes` and `@font-face`.
- A rule inside another rule or at-rule appears under it, as `@media print › .cart`.
- Declarations and custom properties are lines of their rule. You can stage each one by itself, unless the whole rule is on one line.
- At-rules without a block, such as `@import` and `@layer base, theme;`, appear under `top level`.
- Order counts, because a later rule or declaration overrides an earlier one. A rule that moved shows the rule now above it, unless that one changed too. A declaration that moved shows in both places.
- When several rules have the same selector, semdiff matches them by content first, then by order.
- A rule with a new selector shows as renamed when its declarations are the same or similar.

The parser doesn't know all of the newest syntax. semdiff accepts what it doesn't know in a selector or in the condition of an at-rule, such as `@media (width >= 600px)`. In these cases it can't tell where a rule starts or ends, so you can only stage the file by line or by hunk:

- A range with two comparisons, such as `@media (480px <= width < 768px)`. The rules inside it also appear at the top level.
- Statements that only a build tool knows, such as `@plugin "forms";` in Tailwind CSS.
- Old browser hacks, such as `*zoom: 1`, and a doubled `;`.

## Markdown

- Each heading starts an entity that holds its text and smaller headings.
- Text before the first heading appears under `intro`.
- semdiff compares prose word by word.

## Cargo features

Each parser is a Cargo feature, and all are on by default: `lang-typescript` (which includes JavaScript), `lang-rust`, `lang-go`, `lang-python`, `lang-lua`, `lang-swift`, `lang-csharp`, `lang-cpp`, `lang-wgsl`, `lang-shell`, `lang-just`, `lang-make`, `lang-dockerfile`, `lang-html`, `lang-json`, `lang-yaml`, `lang-toml`, `lang-css` and `lang-markdown`. [Installation](installation.md#install-with-cargo) shows how to build with fewer.
