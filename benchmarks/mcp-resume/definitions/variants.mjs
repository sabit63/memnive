// Benchmark views of tools/list. The backend always validates the full contract.
export function view(tools, variant, access) {
  const list = structuredClone(
    tools.filter((t) => access === "normal" || t.name === "memory_read"),
  );
  if (variant === "full") return list;
  const read = list.find((t) => t.name === "memory_read");
  const schema = read.inputSchema;
  if (variant === "compact") {
    // The epoch offset regex is expensive. Keep format checks, action-specific
    // branches and the description of the lower bound.
    for (const def of Object.values(schema.$defs)) {
      if (def.pattern?.startsWith("^(?:(?:19(?:7[1-9]")) delete def.pattern;
    }
    return list;
  }
  if (variant !== "help") throw Error("Unknown variant");
  const resolve = (p) => (p.$ref ? schema.$defs[p.$ref.split("/").at(-1)] : p);
  const properties = {};
  const actions = new Set();
  for (const branch of schema.anyOf) {
    for (const [key, v] of Object.entries(branch.properties)) {
      const prop = resolve(v);
      if (key === "action") {
        if (prop.const) actions.add(prop.const);
        continue;
      }
      const type = prop.type ?? (prop.allOf && resolve(prop.allOf[0]).type);
      properties[key] = type ? { type } : {};
      if (type === "array") properties[key].items = {};
    }
  }
  properties.action = { type: "string", enum: [...actions] };
  read.inputSchema = {
    type: "object",
    properties,
    required: ["action"],
    additionalProperties: false,
  };
  read.description =
    "Skip for self-contained tasks. Check permissions with session. Resume with recent, search by query, find by words, get by ref. Call memory_help for detailed filters and argument combinations. Continue with action and cursor.";
  list.push({
    name: "memory_help",
    description:
      "Arguments for memory_read, including historical searches and pagination.",
    inputSchema: {
      type: "object",
      properties: {},
      additionalProperties: false,
    },
    annotations: read.annotations,
  });
  return list;
}
export function help(read) {
  return (
    read.description +
    "\nUse knownAt (RFC 3339 at or after Unix epoch) for recorded history, validAt for applicability. observedPeriod and occurredPeriod use from/to. Use timeline=true to see changes. For get pass ref unchanged. Continue with action, cursor, optional charBudget."
  );
}
