for (const form of document.querySelectorAll(".semdiff-settings")) {
  const example = form.previousElementSibling.querySelector(".semdiff");
  const toml = form.querySelector(".language-toml");
  const colours = [...form.querySelectorAll("[type=color]")];
  const variable = (input) => `--sd-${input.name.replace("_", "-")}`;
  const changed = new Set();

  const update = () => {
    const theme = form.theme.value;
    const emphasis = form.emphasis.checked;
    example.classList.toggle("sd-dark", theme === "dark");
    example.classList.toggle("sd-light", theme === "light");
    example.classList.toggle("sd-no-emphasis", !emphasis);

    const lines = [];
    if (theme !== "dark") lines.push(`theme = "${theme}"`);
    if (!emphasis) lines.push("emphasis = false");
    if (changed.size) lines.push(...(lines.length ? [""] : []), "[colors]");
    for (const input of colours) {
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
