// Flat ESLint config for the SDK pin checks. It imports nothing, so it works
// with a global ESLint and needs no extra dependency.
export default [
  {
    files: ["**/*.mjs"],
    languageOptions: { ecmaVersion: "latest", sourceType: "module" },
    rules: {
      eqeqeq: "error",
      "no-undef": "error",
      "no-unused-vars": "error",
      "no-var": "error",
      "prefer-const": "error",
    },
  },
];
