import eslint from "@eslint/js";
import globals from "globals";

export default [
  {
    ignores: [".omx/**", "dist/**", "node_modules/**"],
  },
  eslint.configs.recommended,
  {
    files: ["**/*.js", "**/*.mjs"],
    languageOptions: {
      globals: globals.node,
    },
  },
];
