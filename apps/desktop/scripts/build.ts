const result = await Bun.build({
  entrypoints: ["./src/main.ts"],
  outdir: "./dist",
  target: "browser",
  minify: true,
});

if (!result.success) {
  for (const log of result.logs) {
    console.error(log);
  }
  process.exit(1);
}

await Bun.write("./dist/index.html", Bun.file("./index.html"));
await Bun.write("./dist/styles.css", Bun.file("./src/styles.css"));
console.log("Built desktop frontend:", result.outputs.map((o) => o.path));
