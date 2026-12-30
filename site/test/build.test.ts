import { describe, expect, spyOn, test } from "bun:test";
import { buildSite } from "../src/build";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

describe("buildSite", () => {
  test("reports both missing imports when bundling the shell fails", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "buildSite-"));
    const entry = join(tempDir, "broken.js");
    const outDir = join(tempDir, "dist");
    const build = Bun.build;
    const s = spyOn(Bun, "build").mockImplementation((config) =>
      build({ ...config, entrypoints: [entry] }),
    );
    try {
      await Bun.write(entry, 'import "./first.js";\nimport "./second.js";\n');
      const result = buildSite(outDir);
      await expect(result).rejects.toBeInstanceOf(AggregateError);
      await expect(result).rejects.toMatchObject({
        message: "shell bundle failed",
        errors: expect.arrayContaining([
          expect.objectContaining({ message: expect.stringContaining("first.js") }),
          expect.objectContaining({ message: expect.stringContaining("second.js") }),
        ]),
      });
      expect(await Bun.file(join(outDir, "index.html")).exists()).toBe(false);
    } finally {
      s.mockRestore();
      await rm(tempDir, { recursive: true, force: true });
    }
  });

  test("returns outDir on successful build", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "buildSite-"));
    try {
      const outDir = await buildSite(tempDir);
      expect(outDir).toBe(tempDir);
      expect(await Bun.file(join(tempDir, "index.html")).exists()).toBe(true);
      expect(await Bun.file(join(tempDir, "shell.js")).exists()).toBe(true);
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });
});
