import { describe, expect, it } from 'vitest';
import { collectLocalProjectFiles } from './local-project-files';

function fakeFile(name: string, content: string, relPath?: string): File {
  const file = new File([content], name, { type: 'text/plain' });
  if (relPath !== undefined) {
    Object.defineProperty(file, 'webkitRelativePath', { value: relPath });
  }
  return file;
}

describe('collectLocalProjectFiles', () => {
  it('reads only manifest-declared sources and ignores secrets, VCS, and runtime state on folder pick', async () => {
    const manifest = `[project]
name = "Checkout"

[[sources]]
domain = "goal"
role = "primary"
path = "docs/GOALS.md"
adapter = "markdown-heading-v1"

[[sources]]
domain = "ledger"
role = "primary"
path = "work-ledger.yaml"
adapter = "yaml-ledger-v1"
`;
    const list = [
      fakeFile('project.toml', manifest, 'checkout-repo/.awr/project.toml'),
      fakeFile('GOALS.md', '# G-1: Launch\n', 'checkout-repo/docs/GOALS.md'),
      fakeFile('work-ledger.yaml', 'work_items: []\n', 'checkout-repo/work-ledger.yaml'),
      fakeFile('owner.token', 'awr1.secret', 'checkout-repo/.awr/team/owner.token'),
      fakeFile('state.db', 'sqlite', 'checkout-repo/.awr/state.db'),
      fakeFile('.env', 'API_KEY=123', 'checkout-repo/.env'),
      fakeFile('index.ts', 'export {}', 'checkout-repo/src/index.ts'),
      fakeFile('pkg.json', '{}', 'checkout-repo/node_modules/pkg/package.json'),
    ];

    const result = await collectLocalProjectFiles(list);
    expect(result.folderHint).toBe('checkout-repo');
    expect(result.tooLarge).toBe(false);
    expect(result.files.map((f) => f.path).sort()).toEqual([
      '.awr/project.toml',
      'docs/GOALS.md',
      'work-ledger.yaml',
    ]);
  });

  it('collects standard root plan files when picking a folder without a manifest', async () => {
    const list = [
      fakeFile('GOALS.md', '# G-1: Ship\n', 'my-app/GOALS.md'),
      fakeFile('work-ledger.yaml', 'work_items: []\n', 'my-app/work-ledger.yaml'),
      fakeFile('README.md', '# Readme\n', 'my-app/README.md'),
    ];
    const result = await collectLocalProjectFiles(list);
    expect(result.folderHint).toBe('my-app');
    expect(result.files.map((f) => f.path).sort()).toEqual([
      'GOALS.md',
      'work-ledger.yaml',
    ]);
  });

  it('collects directly chosen files while still rejecting sensitive files', async () => {
    const list = [
      fakeFile('GOALS.md', '# G-1: Ship\n'),
      fakeFile('work-ledger.yaml', 'work_items: []\n'),
      fakeFile('.env.local', 'SECRET=1'),
    ];
    const result = await collectLocalProjectFiles(list);
    expect(result.folderHint).toBeUndefined();
    expect(result.files.map((f) => f.path).sort()).toEqual([
      'GOALS.md',
      'work-ledger.yaml',
    ]);
  });
});
