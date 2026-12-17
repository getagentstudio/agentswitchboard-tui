import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";

import {
  checkCheckoutMatchesHead,
  findRepositoryRoot,
  resolveCommit,
  resolveDefaultBase,
} from "./git-revisions.ts";
import { TemporaryGitRepository } from "./test-support/temporary-git-repository.ts";

describe("resolveCommit", () => {
  const repository = new TemporaryGitRepository();
  let first = "";

  before(() => {
    repository.write("crates/alpha/src/lib.rs", "pub fn alpha() {}\n");
    first = repository.commitAll("first");
  });

  after(() => repository.remove());

  test("resolves a revision to its commit object id", async () => {
    const lookup = await resolveCommit(repository.root, "main");

    assert.deepEqual(lookup, { kind: "resolved", objectId: first });
  });

  test("reports an unknown revision", async () => {
    const lookup = await resolveCommit(repository.root, "no-such-branch");

    assert.deepEqual(lookup, { kind: "unknown_revision", revision: "no-such-branch" });
  });

  test("never reads a revision as a git option", async () => {
    const lookup = await resolveCommit(repository.root, "--output=escaped.txt");

    assert.equal(lookup.kind, "unknown_revision");
    assert.equal(existsSync(join(repository.root, "escaped.txt")), false);
  });
});

describe("checkCheckoutMatchesHead", () => {
  const repository = new TemporaryGitRepository();
  let first = "";
  let second = "";
  const selected = ["crates/alpha/src/lib.rs"];

  before(() => {
    repository.write("crates/alpha/src/lib.rs", "pub fn alpha() {}\n");
    repository.write("crates/alpha/src/other.rs", "pub fn other() {}\n");
    first = repository.commitAll("first");
    repository.write("crates/alpha/src/lib.rs", "pub fn alpha() { let _ = 2; }\n");
    second = repository.commitAll("second");
  });

  after(() => repository.remove());

  test("matches when the head is checked out and the selected files are clean", async () => {
    repository.write("crates/alpha/src/other.rs", "pub fn other() { let _ = 3; }\n");

    const state = await checkCheckoutMatchesHead(repository.root, second, selected);

    assert.deepEqual(state, { kind: "matches" });
    repository.git("checkout", "--quiet", "--", "crates/alpha/src/other.rs");
  });

  test("refuses a different checked-out commit", async () => {
    const state = await checkCheckoutMatchesHead(repository.root, first, selected);

    assert.deepEqual(state, { kind: "different_commit", checkedOutObjectId: second });
  });

  test("refuses an unstaged edit to a selected file", async () => {
    repository.write("crates/alpha/src/lib.rs", "pub fn edited() {}\n");

    const state = await checkCheckoutMatchesHead(repository.root, second, selected);

    assert.deepEqual(state, { kind: "modified_files", repositoryRelativePaths: selected });
    repository.git("checkout", "--quiet", "--", "crates/alpha/src/lib.rs");
  });

  test("refuses a staged edit to a selected file", async () => {
    repository.write("crates/alpha/src/lib.rs", "pub fn staged() {}\n");
    repository.git("add", "crates/alpha/src/lib.rs");

    const state = await checkCheckoutMatchesHead(repository.root, second, selected);

    assert.deepEqual(state, { kind: "modified_files", repositoryRelativePaths: selected });
    repository.git("restore", "--staged", "--worktree", "--", "crates/alpha/src/lib.rs");
  });

  test("matches with no files to read, even with an unrelated edit in the working tree", async () => {
    repository.write("crates/alpha/src/other.rs", "pub fn other() { let _ = 4; }\n");

    const state = await checkCheckoutMatchesHead(repository.root, second, []);

    assert.deepEqual(state, { kind: "matches" });
    repository.git("checkout", "--quiet", "--", "crates/alpha/src/other.rs");
  });
});

describe("findRepositoryRoot and resolveDefaultBase", () => {
  const repository = new TemporaryGitRepository();
  let base = "";
  let head = "";

  before(() => {
    repository.write("crates/alpha/src/lib.rs", "pub fn alpha() {}\n");
    base = repository.commitAll("base");
    repository.write("crates/alpha/src/clock.rs", "pub fn clock() {}\n");
    head = repository.commitAll("head");
  });

  after(() => repository.remove());

  test("finds the repository root from a subdirectory", async () => {
    const root = await findRepositoryRoot(join(repository.root, "crates", "alpha"));

    assert.deepEqual(root, {
      kind: "found",
      path: repository.git("rev-parse", "--show-toplevel"),
    });
  });

  test("says when a directory is not inside a git repository", async () => {
    const outside = mkdtempSync(join(tmpdir(), "review-checks-not-a-repository-"));
    try {
      const root = await findRepositoryRoot(outside);

      assert.equal(root.kind, "not_a_repository");
    } finally {
      rmSync(outside, { recursive: true, force: true });
    }
  });

  test("resolves the default base to where the head left origin/main", async () => {
    repository.git("update-ref", "refs/remotes/origin/main", base);

    const defaultBase = await resolveDefaultBase(repository.root, head);
    repository.git("update-ref", "-d", "refs/remotes/origin/main");

    assert.deepEqual(defaultBase, { kind: "resolved", objectId: base });
  });

  test("fails the default base when there is no origin/main", async () => {
    const defaultBase = await resolveDefaultBase(repository.root, head);

    assert.equal(defaultBase.kind, "git_failed");
  });
});
