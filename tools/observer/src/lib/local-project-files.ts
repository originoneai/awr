/**
 * Browser-side collector for Personal AWR project files.
 *
 * Filters out source code, build outputs, VCS directories, SQLite state, and
 * credentials before reading a single byte so picking an entire repository
 * folder stays fast (<50 ms) and never uploads secrets or binaries.
 */

export interface CollectedLocalFile {
  path: string;
  text: string;
}

export interface LocalProjectCollection {
  folderHint?: string;
  files: CollectedLocalFile[];
  skippedCount: number;
  tooLarge: boolean;
}

const MAX_FILES = 64;
const MAX_SINGLE_BYTES = 1024 * 1024; // 1 MiB
const MAX_TOTAL_BYTES = 3_500_000; // 3.5 MiB

const IGNORED_DIRS = new Set([
  '.git',
  'node_modules',
  'target',
  'dist',
  'build',
  '.next',
  '.nuxt',
  '.venv',
  'venv',
  '__pycache__',
  'vendor',
  'coverage',
]);

const IGNORED_AWR_SUBDIRS = new Set([
  'team',
  'artifacts',
  'cache',
  'mutations',
  'backups',
  'logs',
  'locks',
]);

const ALLOWED_EXTENSIONS = ['.md', '.markdown', '.yaml', '.yml', '.toml', '.json'];

const STANDARD_ROOT_FILENAMES = new Set([
  'goals.md',
  'goal.md',
  'work-ledger.yaml',
  'work-ledger.yml',
  'ledger.yaml',
  'ledger.yml',
  'tasks.md',
  'work.md',
  'work-ledger.md',
]);

function normalizeRelPath(raw: string): string {
  return raw
    .replace(/\\/g, '/')
    .replace(/^\/+/, '')
    .replace(/^\.\//, '');
}

function isSensitiveOrRuntimePath(relPath: string): boolean {
  const lower = relPath.toLowerCase();
  const segments = lower.split('/').filter(Boolean);
  if (segments.length === 0) return true;
  if (segments.some((seg) => seg === '..' || IGNORED_DIRS.has(seg))) return true;
  if (segments[0] === '.awr') {
    if (segments.length >= 2 && IGNORED_AWR_SUBDIRS.has(segments[1])) return true;
    const base = segments[segments.length - 1];
    if (base.startsWith('state.db') || base.startsWith('local-companion.db')) return true;
    if (base === 'team-binding.json' || base === 'runtime-binding.json') return true;
  }
  const fileName = segments[segments.length - 1];
  if (
    fileName === '.env' ||
    fileName.startsWith('.env.') ||
    fileName.endsWith('.token') ||
    fileName.endsWith('.pem') ||
    fileName.endsWith('.key')
  ) {
    return true;
  }
  return false;
}

function hasAllowedExtension(relPath: string): boolean {
  const lower = relPath.toLowerCase();
  return ALLOWED_EXTENSIONS.some((ext) => lower.endsWith(ext));
}

function extractDeclaredSourcePaths(manifestToml: string): string[] {
  const paths: string[] = [];
  const lineRe = /^\s*path\s*=\s*["']([^"'\r\n]+)["']/gm;
  let match: RegExpExecArray | null = lineRe.exec(manifestToml);
  while (match !== null) {
    const clean = normalizeRelPath(match[1]).replace(/\/+$/, '');
    if (clean && !isSensitiveOrRuntimePath(clean)) {
      paths.push(clean);
    }
    match = lineRe.exec(manifestToml);
  }
  return paths;
}

async function readFileAsText(file: File): Promise<string> {
  if (typeof file.text === 'function') {
    return file.text();
  }
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '');
    reader.onerror = () => reject(reader.error ?? new Error('Failed to read file'));
    reader.readAsText(file);
  });
}

export async function collectLocalProjectFiles(
  input: FileList | readonly File[],
): Promise<LocalProjectCollection> {
  const rawList = Array.from(input);
  if (rawList.length === 0) {
    return { files: [], skippedCount: 0, tooLarge: false };
  }

  // Detect whether files came from a directory picker (shared top-level webkitRelativePath).
  const relativePaths = rawList.map((file) => {
    const rel = (file as File & { webkitRelativePath?: string }).webkitRelativePath;
    return rel && rel.includes('/') ? normalizeRelPath(rel) : normalizeRelPath(file.name);
  });

  const isFolderPick = relativePaths.every((p) => p.includes('/'));
  let folderHint: string | undefined;
  let strippedEntries: Array<{ relPath: string; file: File }> = [];

  if (isFolderPick) {
    const firstSegment = relativePaths[0].split('/')[0];
    const allShareRoot = firstSegment && relativePaths.every((p) => p.startsWith(`${firstSegment}/`));
    if (allShareRoot) {
      folderHint = firstSegment;
      strippedEntries = rawList.map((file, idx) => ({
        relPath: relativePaths[idx].slice(firstSegment.length + 1),
        file,
      }));
    } else {
      strippedEntries = rawList.map((file, idx) => ({
        relPath: relativePaths[idx],
        file,
      }));
    }
  } else {
    strippedEntries = rawList.map((file, idx) => ({
      relPath: relativePaths[idx],
      file,
    }));
  }

  const safeEntries = strippedEntries.filter(
    ({ relPath }) => relPath && !isSensitiveOrRuntimePath(relPath) && hasAllowedExtension(relPath),
  );
  const skippedCount = rawList.length - safeEntries.length;

  let selected: Array<{ relPath: string; file: File }> = [];

  if (isFolderPick) {
    const manifestEntry = safeEntries.find((e) => e.relPath === '.awr/project.toml');
    if (manifestEntry) {
      const manifestText =
        manifestEntry.file.size <= MAX_SINGLE_BYTES
          ? await readFileAsText(manifestEntry.file)
          : '';
      const declaredPaths = extractDeclaredSourcePaths(manifestText);
      const selectedMap = new Map<string, File>();
      selectedMap.set(manifestEntry.relPath, manifestEntry.file);

      for (const entry of safeEntries) {
        if (entry.relPath === '.awr/project.toml') continue;
        const matchesDeclared = declaredPaths.some(
          (dp) => entry.relPath === dp || entry.relPath.startsWith(`${dp}/`),
        );
        const matchesRootFallback =
          !entry.relPath.includes('/') && STANDARD_ROOT_FILENAMES.has(entry.relPath.toLowerCase());
        if (matchesDeclared || matchesRootFallback) {
          selectedMap.set(entry.relPath, entry.file);
        }
      }
      selected = Array.from(selectedMap.entries()).map(([relPath, file]) => ({ relPath, file }));
    } else {
      // Manifest-free folder pick: collect standard root plan & goal documents.
      selected = safeEntries.filter(
        ({ relPath }) => !relPath.includes('/') && STANDARD_ROOT_FILENAMES.has(relPath.toLowerCase()),
      );
    }
  } else {
    // Explicit individual files selected by user.
    selected = safeEntries;
  }

  const files: CollectedLocalFile[] = [];
  let totalBytes = 0;
  let tooLarge = false;

  for (const { relPath, file } of selected) {
    if (files.length >= MAX_FILES) {
      tooLarge = true;
      break;
    }
    if (file.size > MAX_SINGLE_BYTES) {
      tooLarge = true;
      continue;
    }
    const text = await readFileAsText(file);
    const bytes = new TextEncoder().encode(text).length;
    if (bytes > MAX_SINGLE_BYTES || totalBytes + bytes > MAX_TOTAL_BYTES) {
      tooLarge = true;
      break;
    }
    totalBytes += bytes;
    files.push({ path: relPath, text });
  }

  return {
    ...(folderHint ? { folderHint } : {}),
    files,
    skippedCount,
    tooLarge,
  };
}
