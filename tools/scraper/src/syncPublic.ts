import { syncPublicSources } from "./publicSources.js";

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const only = { "--only=eudtools": "eudtools", "--only=scr-ums": "scr-ums" } as const;
  if (args.length > 1 || args.some((arg) => !(arg in only))) {
    throw new Error("Usage: npm run sync-public -- [--only=eudtools|--only=scr-ums]");
  }
  const summaries = await syncPublicSources(
    undefined, args.length ? only[args[0] as keyof typeof only] : "all"
  );
  for (const summary of summaries) {
    console.error(
      `${summary.outputFile}: rows=${summary.rows} commit=${summary.commit}`
    );
  }
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
