for (const form of document.querySelectorAll(".semdiff-settings")) {
  const example = form.previousElementSibling.querySelector(".semdiff");
  const toml = form.querySelector(".language-toml");
  const colours = [...form.querySelectorAll("[type=color]")];
  const variable = (input) => `--sd-${input.name.replace("_", "-")}`;
  const changed = new Set();

  const update = () => {
    const theme = form.theme.value;
    const emphasis = form.emphasis.checked;
    const syntax = form.syntax.value;
    const changedLines = form.changed_lines.value;
    const recorded = `[data-syntax="${syntax}"][data-emphasis="${emphasis}"][data-changed-lines="${changedLines}"]`;
    example.innerHTML = form.querySelector(recorded).innerHTML;
    example.classList.toggle("sd-dark", theme === "dark");
    example.classList.toggle("sd-light", theme === "light");
    example.classList.toggle("sd-all", syntax === "all");

    const lines = [];
    if (theme !== "dark") lines.push(`theme = "${theme}"`);
    if (!emphasis) lines.push("emphasis = false");
    if (syntax !== "added") lines.push(`syntax = "${syntax}"`);
    if (changedLines !== "removed-first") lines.push(`changed_lines = "${changedLines}"`);
    if (changed.size) lines.push("[colors]");
    for (const input of colours) {
      // semdiff only draws these with `syntax = "all"`.
      input.disabled = input.name.endsWith("_background") && syntax !== "all";
      if (changed.has(input)) {
        example.style.setProperty(variable(input), input.value);
        lines.push(`${input.name} = "${input.value}"`);
      } else {
        example.style.removeProperty(variable(input));
        input.value = getComputedStyle(example).getPropertyValue(variable(input)).trim();
      }
    }
    toml.textContent = lines.join("\n") || "# Every setting has its default.";
  };

  form.addEventListener("input", ({ target }) => {
    if (target.type === "color") changed.add(target);
    update();
  });
  form.addEventListener("reset", () => {
    changed.clear();
    // The controls get their defaults after this event.
    setTimeout(update);
  });
  update();
  form.hidden = false;
}
