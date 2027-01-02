import { expect, test } from "@playwright/test";

test.describe("crashdb overview and crash player", () => {
  test("opens overview first, navigates into a scenario subpage, and walks through every step", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (err) => errors.push(err.message));

    await page.goto("/");
    await expect(
      page.getByRole("heading", { level: 1, name: /crashdb/i }),
    ).toBeVisible();
    await expect(
      page.getByRole("heading", { level: 2, name: "Promise." }),
    ).toBeVisible();
    await expect(
      page.getByRole("heading", { level: 2, name: "Scenarios." }),
    ).toBeVisible();

    await page
      .getByRole("link", { name: "Power cut after fsync, before reply" })
      .click();
    await expect(page).toHaveURL(/#\/player\/after-sync-crash$/);
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 78");

    const nextBtn = page.getByRole("button", { name: "Next", exact: true });
    const backBtn = page.getByRole("button", { name: "Back", exact: true });

    await expect(backBtn).toBeDisabled();

    let sawCrashWipe = false;

    for (let step = 1; step <= 78; step += 1) {
      if (step <= 5 || step >= 74) {
        await nextBtn.click();
      } else {
        await page.keyboard.press("ArrowRight");
      }
      await expect(page.getByTestId("step-counter")).toHaveText(
        `Step ${step} / 78`,
      );
      if (await page.getByTestId("cache-wiped").isVisible()) {
        sawCrashWipe = true;
      }
    }

    expect(sawCrashWipe).toBe(true);
    await expect(nextBtn).toBeDisabled();
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "Promise verified",
    );
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "5/5 confirmed survived",
    );
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "1 synced-before-reply recovered",
    );

    await backBtn.click();
    await expect(page.getByTestId("step-counter")).toHaveText("Step 77 / 78");

    await page.keyboard.press("ArrowLeft");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 76 / 78");

    await page.getByRole("link", { name: /Back to overview/i }).click();
    await expect(
      page.getByRole("heading", { level: 2, name: "Scenarios." }),
    ).toBeVisible();

    expect(errors).toEqual([]);
  });

  test("opens Full tour from CTA and jumps to crash, recovery, and split B+ tree", async ({
    page,
  }) => {
    await page.goto("/");
    await page
      .getByRole("link", { name: /Open the interactive crash player/i })
      .click();
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 169");

    await page.keyboard.press("c");
    await expect(page.getByTestId("step-title")).toContainText("POWER LOST");
    await expect(page.getByTestId("cache-wiped")).toBeVisible();

    await page.keyboard.press("r");
    await expect(page.getByTestId("step-title")).toContainText(
      "Database restarts after crash",
    );

    await page.keyboard.press("End");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 169 / 169");
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "7/7 confirmed survived",
    );
    await expect(page.getByText("Internal root")).toBeVisible();
    await expect(
      page.getByText("Retry winter discount with stale price"),
    ).toBeVisible();

    await page.keyboard.press("Home");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 169");
  });

  test("loads a custom .jsonl file and reports malformed uploads cleanly", async ({
    page,
  }) => {
    await page.goto("/#/player");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 169");

    const fileInput = page.locator("#jsonl-upload");
    const validRecording = [
      '{"format":"crashdb-events","version":1}',
      '{"n":1,"event":"begin","tx":1,"goal":"Custom uploaded write"}',
      '{"n":2,"event":"change","tx":1,"key":"hello","value":"world"}',
      '{"n":3,"event":"journal_write","file":"data.wal","offset":0,"bytes":96}',
      '{"n":4,"event":"sync","file":"data.wal"}',
      '{"n":5,"event":"confirmed","tx":1}',
      '{"n":6,"event":"crash"}',
      '{"n":7,"event":"open"}',
      '{"n":8,"event":"replayed","tx":1}',
      '{"n":9,"event":"open_end"}',
    ].join("\n");

    await fileInput.setInputFiles({
      name: "custom-test.jsonl",
      mimeType: "application/x-ndjson",
      buffer: Buffer.from(validRecording, "utf8"),
    });

    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 9");
    await page.keyboard.press("End");
    await expect(page.getByText("Custom uploaded write")).toBeVisible();
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "1/1 confirmed survived",
    );

    await fileInput.setInputFiles({
      name: "broken.jsonl",
      mimeType: "application/x-ndjson",
      buffer: Buffer.from('{"format":"wrong","version":99}\n', "utf8"),
    });

    await expect(page.getByRole("alert")).toContainText("crashdb-events");
  });

  test("fits desktop and mobile viewports without horizontal overflow on overview and player", async ({
    page,
  }) => {
    await page.goto("/");
    await expect(
      page.getByRole("heading", { level: 2, name: "Scenarios." }),
    ).toBeVisible();
    const overviewOverflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(overviewOverflow).toBeLessThanOrEqual(1);

    await page
      .getByRole("link", { name: /Open the interactive crash player/i })
      .click();
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 169");
    await page.keyboard.press("End");
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "Promise verified",
    );

    const playerOverflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(playerOverflow).toBeLessThanOrEqual(1);
  });

  test("skip link keeps the active player route and focuses the heading", async ({
    page,
  }) => {
    await page.goto("/#/player/after-sync-crash");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 78");

    await page.keyboard.press("Tab");
    await page.keyboard.press("Enter");

    await expect(page).toHaveURL(/#\/player\/after-sync-crash$/);
    await expect(page.locator("#main-heading")).toBeFocused();
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 78");
  });

  test("uploading a custom .jsonl from overview opens it without bundled overwrite", async ({
    page,
  }) => {
    let bundledRequests = 0;
    await page.route("**/recordings/*.jsonl", async (route) => {
      bundledRequests += 1;
      await route.continue();
    });

    await page.goto("/");
    await expect(
      page.getByRole("heading", { level: 2, name: "Scenarios." }),
    ).toBeVisible();

    const customRecording = [
      '{"format":"crashdb-events","version":1}',
      '{"n":1,"event":"begin","tx":1,"goal":"Uploaded from overview"}',
      '{"n":2,"event":"journal_write","file":"data.wal","offset":0,"bytes":80}',
      '{"n":3,"event":"sync","file":"data.wal"}',
      '{"n":4,"event":"confirmed","tx":1}',
      '{"n":5,"event":"crash"}',
      '{"n":6,"event":"open"}',
      '{"n":7,"event":"replayed","tx":1}',
      '{"n":8,"event":"open_end"}',
    ].join("\n");

    await page.locator("#overview-jsonl-upload").setInputFiles({
      name: "from-overview.jsonl",
      mimeType: "application/x-ndjson",
      buffer: Buffer.from(customRecording, "utf8"),
    });

    await expect(page).toHaveURL(/#\/player\/custom$/);
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 8");
    await expect(
      page.getByRole("heading", { level: 1, name: "from-overview.jsonl" }),
    ).toBeVisible();
    await page.keyboard.press("End");
    await expect(page.getByText("Uploaded from overview")).toBeVisible();
    expect(bundledRequests).toBe(0);
  });

  test("aborts in-flight scenario fetch when returning to overview so title stays overview", async ({
    page,
  }) => {
    const gate: { release: (() => void) | null } = { release: null };
    await page.route(
      "**/recordings/tree-split-and-refusal.jsonl",
      async (route) => {
        await new Promise<void>((resolve) => {
          gate.release = resolve;
        });
        await route.continue();
      },
    );

    await page.goto("/");
    await page
      .getByRole("link", { name: /Open the interactive crash player/i })
      .click();
    await expect(page).toHaveURL(/#\/player\/tree-split-and-refusal$/);

    await page.getByRole("link", { name: /Back to overview/i }).click();
    await expect(page).toHaveURL(/#\/$/);
    gate.release?.();
    await page.waitForTimeout(150);
    await expect(page).toHaveTitle("crashdb — wind-up systems");
  });
});
