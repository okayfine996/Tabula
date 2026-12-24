// The grid in the hero. It behaves like the one in the app: a change is staged,
// the SQL is shown, and only a commit makes it the new value.
const demo = document.querySelector(".demo");
const panel = demo.querySelector("pre");
const status = demo.querySelector("output");
const [discard, commit] = demo.querySelectorAll(".commit button");
const text = demo.dataset;
const rows = [...demo.querySelectorAll("tbody tr")].map((row) => ({
  keys: [...row.querySelectorAll("[data-key]")].map((cell) => [cell.dataset.key, cell.textContent]),
  fields: [...row.querySelectorAll("input, select")].map((input) => ({
    input,
    cell: input.closest("td"),
    saved: input.value,
  })),
}));

const isNumber = (value) => /^\d{1,8}(\.\d{1,2})?$/.test(value);
const isValid = ({ input }) => input.name !== "amount" || isNumber(input.value);
const isStaged = (field) => isValid(field) && field.input.value !== field.saved;
const literal = (name, value) => (name === "status" ? `'${value}'` : value);

function add(parent, content, className) {
  const part = document.createElement("span");
  part.textContent = content;
  if (className) part.className = className;
  parent.append(part);
}

function statement({ keys, fields }) {
  const line = document.createElement("div");
  add(line, "UPDATE", "sql-key");
  add(line, ' "orders"\n');
  add(line, "SET", "sql-key");
  fields.filter(isStaged).forEach(({ input }, index) => {
    add(line, `${index ? "," : ""} "${input.name}" = `);
    add(line, literal(input.name, input.value), "sql-new");
  });
  const checks = [...keys, ...fields.map(({ input, saved }) => [input.name, literal(input.name, saved)])];
  checks.forEach(([name, value], index) => {
    add(line, index ? "\n  AND" : "\nWHERE", "sql-key");
    add(line, ` "${name}" = ${value}`);
  });
  add(line, ";\n\n");
  return line;
}

function render(message) {
  const staged = rows.filter((row) => row.fields.some(isStaged));
  const fields = rows.flatMap((row) => row.fields);
  for (const field of fields) {
    field.cell.classList.toggle("staged", isStaged(field));
    field.cell.classList.toggle("invalid", !isValid(field));
    field.input.setAttribute("aria-invalid", String(!isValid(field)));
  }
  const invalid = fields.some((field) => !isValid(field));
  panel.classList.toggle("empty", staged.length === 0);
  if (staged.length) panel.replaceChildren(...staged.map(statement));
  else panel.textContent = text.empty;
  commit.disabled = invalid || staged.length === 0;
  discard.disabled = !invalid && staged.length === 0;
  if (invalid) status.value = text.invalid;
  else status.value = message ?? count(staged.length, "staged");
}

function count(rowCount, kind) {
  if (rowCount === 0) return text.none;
  return (rowCount === 1 ? text[`${kind}One`] : text[`${kind}Many`]).replace("{n}", rowCount);
}

for (const { input } of rows.flatMap((row) => row.fields)) {
  input.disabled = false;
  input.addEventListener("input", () => render());
}

discard.addEventListener("click", () => {
  for (const field of rows.flatMap((row) => row.fields)) field.input.value = field.saved;
  render(text.discarded);
});

commit.addEventListener("click", () => {
  const written = rows.filter((row) => row.fields.some(isStaged)).length;
  for (const field of rows.flatMap((row) => row.fields).filter(isStaged)) {
    field.saved = field.input.value;
    field.cell.classList.add("written");
    field.cell.addEventListener("animationend", () => field.cell.classList.remove("written"), { once: true });
  }
  render(count(written, "written"));
});

// One change is staged from the start, so the page shows what the grid does before anyone touches it.
rows[1].fields[0].input.value = text.first;
render();
