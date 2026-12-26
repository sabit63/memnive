import { DatabaseSync, constants } from "node:sqlite";
import { isDeepStrictEqual } from "node:util";

// No user database, extensions, attachments, writes or arbitrary functions.
export function execute(schema, rows, sql) {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(schema);
    const add = db.prepare("INSERT INTO tickets VALUES(?,?,?,?,?)");
    for (const row of rows) add.run(...row);
    if (
      !/^\s*select\b/iu.test(sql) ||
      sql.trim().replace(/;$/u, "").includes(";") ||
      sql.length > 2048
    )
      throw Error("Use one SELECT");
    db.setAuthorizer((op, table, fn) => {
      const allowed =
        op === constants.SQLITE_SELECT ||
        (op === constants.SQLITE_READ && table === "tickets") ||
        (op === constants.SQLITE_FUNCTION &&
          [
            "count",
            "sum",
            "coalesce",
            "lower",
            "upper",
            "trim",
            "max",
            "min",
            "ifnull",
          ].includes(fn));
      return allowed ? constants.SQLITE_OK : constants.SQLITE_DENY;
    });
    const statement = db.prepare(sql);
    statement.setReturnArrays(true);
    const output = [];
    for (const row of statement.iterate()) {
      output.push(row);
      if (output.length > 100) throw Error("Too many rows");
    }
    return output;
  } finally {
    db.close();
  }
}
export function check(schema, sql, tests) {
  return tests.map(({ rows, expected }) => {
    try {
      const actual = execute(schema, rows, sql);
      return { passed: isDeepStrictEqual(actual, expected), actual };
    } catch (error) {
      return { passed: false, error: error.message };
    }
  });
}
