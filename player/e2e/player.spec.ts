import { expect, test } from "@playwright/test";

test.describe("crashdb crash player", () => {
  test("walks through an entire real scenario step by step with Next, Back, and keyboard", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (err) => errors.push(err.message));

    await page.goto("/");
    await expect(
      page.getByRole("heading", { level: 1, name: /crashdb/i }),
    ).toBeVisible();

    await page.getByRole("button", { name: "Crash before reply" }).click();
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

    expect(errors).toEqual([]);
  });

  test("shows B+ tree split, refused condition, crash & recovery jumps on Full tour", async ({
    page,
  }) => {
    await page.goto("/");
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
    await page.goto("/");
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

  test("fits the viewport without horizontal overflow on desktop and mobile", async ({
    page,
  }) => {
    await page.goto("/");
    await expect(page.getByTestId("step-counter")).toHaveText("Step 0 / 169");
    await page.keyboard.press("End");
    await expect(page.getByTestId("promise-verdict")).toContainText(
      "Promise verified",
    );

    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(overflow).toBeLessThanOrEqual(1);
  });
});
