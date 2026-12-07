/**
 * Read-only recognition of `github-pr-snapshot-v1` works on the project map.
 *
 * Identity is the adapter's external key `{owner}/{repo}#{number}`. Derived PR
 * status mirrors the built-in mapping in `adapters/github-pr-snapshot` /
 * `crates/awr-source/src/github_pr.rs` using the projected `status` and the
 * adapter's `next_action` / `blocker` strings — never a second invent table.
 * Keys that do not match the identity pattern are left alone so older ledger
 * snapshots stay unchanged.
 */
(function (root) {
  'use strict';

  const commonJS = typeof module !== 'undefined' && module.exports;

  /** Exact next_action strings emitted by github-pr-snapshot-v1. */
  const NEXT = Object.freeze({
    draft: 'Mark the pull request ready for review.',
    waiting_review: 'Wait for review.',
    changes_requested: 'Address the review feedback.',
    approved_waiting_merge: 'Wait for merge.',
  });

  const PR_STATUSES = Object.freeze([
    'draft',
    'waiting_review',
    'changes_requested',
    'approved_waiting_merge',
    'merged',
    'cancelled',
  ]);

  const PR_KEY = /^([^/\s#]+)\/([^/\s#]+)#(\d+)$/;

  /** Parse `{owner}/{repo}#{number}` or return null. */
  function parseGithubPrKey(key) {
    if (typeof key !== 'string') return null;
    const match = PR_KEY.exec(key);
    if (!match) return null;
    return {
      owner: match[1],
      repo: match[2],
      number: Number(match[3]),
      identity: `${match[1]}/${match[2]}#${match[3]}`,
      repoKey: `${match[1]}/${match[2]}`,
    };
  }

  /**
   * Derived GitHub PR status for map filters/badges. Returns null when the key
   * is not a PR identity or the projected facts are not enough to mirror the
   * adapter (unknown spellings stay unset — never guessed).
   */
  function deriveGithubPrStatus(node) {
    const parsed = parseGithubPrKey(node && (node.key || node.id));
    if (!parsed) return null;
    const status = node.status;
    const next = typeof node.next_action === 'string' ? node.next_action : '';
    const blocker = typeof node.blocker === 'string' ? node.blocker : '';
    if (status === 'completed') return 'merged';
    if (status === 'cancelled') return 'cancelled';
    if (status === 'draft' || next === NEXT.draft) return 'draft';
    if (status === 'in_progress' || status === 'claimed' || next === NEXT.changes_requested) {
      return 'changes_requested';
    }
    if (status === 'blocked') {
      if (next === NEXT.approved_waiting_merge || /approved/i.test(blocker)) {
        return 'approved_waiting_merge';
      }
      if (next === NEXT.waiting_review || /waiting for review/i.test(blocker) || !next) {
        return 'waiting_review';
      }
      return null;
    }
    return null;
  }

  function githubPrInfo(node) {
    const parsed = parseGithubPrKey(node && (node.key || node.id));
    if (!parsed) return null;
    const prStatus = deriveGithubPrStatus(node);
    if (!prStatus) return { ...parsed, prStatus: null };
    return { ...parsed, prStatus };
  }

  const api = { PR_STATUSES, NEXT, parseGithubPrKey, deriveGithubPrStatus, githubPrInfo };
  if (commonJS) module.exports = api;
  else {
    root.AWR_PROJECT_MAP = root.AWR_PROJECT_MAP || {};
    root.AWR_PROJECT_MAP.githubPr = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
