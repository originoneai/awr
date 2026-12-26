import { CHECK_VOCABULARY, OPERATION_VOCABULARY, STATUS_LABELS } from '../../i18n/human-language';

const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b/gi;
/** Git object ids and sha256 digests. */
const LONG_HEX = /\b[0-9a-f]{40,64}\b/gi;
const ULID = /\b[0-9A-HJKMNP-TV-Z]{26}\b/g;

function shorten(id: string): string {
  return `${id.slice(0, 8)}…`;
}

/**
 * A sentence a reporter wrote, with its long machine identifiers (UUIDs, git object ids and digests,
 * ULIDs) cut to their first eight characters so they stop drowning the words around them. Nothing
 * else changes. Original reports remain in retained service history.
 */
export function abbreviateIds(text: string): string {
  return text.replace(UUID, shorten).replace(LONG_HEX, shorten).replace(ULID, shorten);
}

/** A dotted or snake_case machine name inside a sentence ("delivery.finalize", "local_git.manifest"). */
const MACHINE_NAME = /\b[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+\b|\b[a-z]+_[a-z_]+\b/g;

function knownName(name: string, zh: boolean): string | null {
  if (Object.prototype.hasOwnProperty.call(OPERATION_VOCABULARY, name)) {
    const entry = OPERATION_VOCABULARY[name];
    return zh ? entry.zh : entry.en;
  }
  if (Object.prototype.hasOwnProperty.call(CHECK_VOCABULARY, name)) return CHECK_VOCABULARY[name][zh ? 0 : 1];
  return null;
}

/**
 * Present the business sentence without protocol names or machine identifiers.
 * The original report remains in the service's retained project history.
 */
export function readableSentence(text: string, language: string): string {
  const zh = language.toLowerCase().startsWith('zh');
  const reference = zh ? '相关记录' : 'the related record';
  return text
    .replace(UUID, reference)
    .replace(LONG_HEX, reference)
    .replace(ULID, reference)
    .replace(/\bAWR-[A-Z0-9]+(?:-[A-Z0-9]+)+\b/g, reference)
    .replace(/\bsha256:[a-f0-9]+/gi, reference)
    .replace(MACHINE_NAME, (name) => knownName(name, zh) ?? (zh ? '相关操作' : 'the related operation'))
    .replace(/\b[A-Z][A-Za-z]*(?:Error|Exception)\b/g, zh ? '执行问题' : 'an execution problem');
}

const INTERNAL_FIELDS = new Set([
  'actor_id', 'client_id', 'session_id', 'execution_id', 'claim_id', 'receipt_id', 'credential_id',
  'source_snapshot_id', 'workstream_id', 'decision_id', 'request_id', 'request_key', 'contract_hash',
  'baseline_digest', 'candidate_id', 'candidate_digest', 'project_revision', 'decision_version', 'allowed_responder_person_ids',
]);
const DIAGNOSTIC_FIELDS = new Set(['status', 'state', 'reason', 'actor', 'client', 'source', 'path']);
const ERROR_CODE = /\b(?:Forbidden|Unauthenticated|SessionExpired|CursorExpired|ContextIncomplete|ResponseTooLarge|InvalidInput|BadGateway)\b/i;
const INTERNAL_TOKEN = /\b(?:client|actor|session|execution|claim|receipt|credential|snapshot|workstream|decision|request|agent)[_-](?=[a-z0-9_-]*\d)[a-z0-9_-]+\b/i;
const NUMBERED_ROLE = /\b(?:client|actor|session|execution|claim|receipt|credential|snapshot|workstream|decision|request|agent|dev)\d[a-z0-9]*\b/i;
const NETWORK_ADDRESS = /\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b/;
const RELEASE_VERSION = /(?:\b(?:releases?|version)[\s/_-]+v?|版本\s*v?)\d+(?:\.\d+){3}(?:[-+][\w.-]+)?/gi;
const DIAGNOSTIC_RECORD = new RegExp(`^\\s*["']?(?:${[...DIAGNOSTIC_FIELDS].join('|')})["']?\\s*[:：=]`, 'im');
const PATH_ROOT = /(?:[A-Za-z]:\\|\/(?:Users|home|var|private|tmp|opt|etc|srv)\/|~\/|\b(?:crates|tools|src|target|\.local)\/)/;
const SYSTEM_PATH = new RegExp(PATH_ROOT.source + /[^\s<>"']+/.source);
const OPAQUE_URL_COMPONENT = new RegExp([UUID.source, LONG_HEX.source, ULID.source, INTERNAL_TOKEN.source].join('|'), 'i');
const SENSITIVE_FIELD = /(?:^payload$|(?:authorization|cookie|credential|password|passwd|passphrase|secret|token|(?:api|private|access|signing)[_-]?key)\d*(?:$|[_-]))/i;

function internalField(field: string): boolean {
  return INTERNAL_FIELDS.has(field) || /_(?:id|hash|digest)$/.test(field);
}

function hasNetworkAddress(text: string): boolean {
  const prose = text.replace(RELEASE_VERSION, '');
  return NETWORK_ADDRESS.test(prose) || [...prose.matchAll(/(?<![a-z0-9_:])[a-f0-9]*:[a-f0-9:.]+(?![a-z0-9_:])/gi)]
    .some(([value]) => URL.canParse(`http://[${value.replace(/\.+$/, '')}]/`));
}

function diagnosticValue(field: string, value: string): boolean {
  const scalar = value.replace(/^["']|["']$/g, '').replace(/[.!?]+$/, '');
  return ERROR_CODE.test(scalar) || INTERNAL_TOKEN.test(scalar) || NUMBERED_ROLE.test(scalar) || SYSTEM_PATH.test(scalar)
    || ['status', 'state'].includes(field) && Object.hasOwn(STATUS_LABELS, scalar.toLowerCase());
}

function removeDiagnosticAssignments(text: string): string {
  return text.replace(/["']?\b([a-z][a-z0-9_]*)["']?\s*([:：=])\s*("[^"\n]*"|'[^'\n]*'|[^\s,;]+)/gi,
    (original, rawField: string, separator: string, value: string, offset: number) => {
      const field = rawField.toLowerCase();
      if (internalField(field) || DIAGNOSTIC_FIELDS.has(field) && (separator === '=' || diagnosticValue(field, value))) return '';
      const lineStart = text.lastIndexOf('\n', offset - 1) + 1;
      return field === 'reason' && text.slice(lineStart, offset).trim() !== ''
        ? value.replace(/^["']|["']$/g, '') : original;
    });
}

function diagnosticContent(text: string): boolean {
  return /[{}\[\]]|```|%[a-f0-9]{2}/i.test(text)
    || [...text.matchAll(/["']?\b([a-z][a-z0-9_-]*)["']?\s*([:：=])/gi)]
      .some(([, field, separator]) => SENSITIVE_FIELD.test(field)
        || DIAGNOSTIC_FIELDS.has(field.toLowerCase()) || separator === '=' || /[_-]|[a-z][A-Z]/.test(field))
    || /\bBearer\s+\S+|-----BEGIN [A-Z ]*PRIVATE KEY-----|^\s*(?:Traceback\b|at\s+\S+\s*\([^\n]+:\d+)/im.test(text);
}

function decodeReferencePart(text: string): string | null {
  for (let depth = 0; depth < 4; depth += 1) {
    let decoded: string;
    try { decoded = decodeURIComponent(text); } catch { return null; }
    if (decoded === text) return text;
    text = decoded;
  }
  return /%[a-f0-9]{2}/i.test(text) ? null : text;
}

function businessUrl(text: string, reference: string): string {
  let url: URL;
  try { url = new URL(text); } catch { return reference; }
  if (/^(?:(?:[a-z0-9-]+\.)*localhost|127(?:\.\d+){3}|\[::1\]|0\.0\.0\.0)$/.test(url.hostname.replace(/\.$/, ''))
    || hasNetworkAddress(url.hostname) || url.username || url.password || /^\/v\d+\/(?:projects|web)(?:\/|$)/.test(url.pathname)) return reference;
  const pathname = decodeReferencePart(url.pathname);
  if (pathname === null || diagnosticContent(pathname)
    || /^\/v\d+\/(?:projects|web)(?:\/|$)/.test(pathname)
    || OPAQUE_URL_COMPONENT.test(url.hostname) || OPAQUE_URL_COMPONENT.test(pathname)
    || hasNetworkAddress(pathname) || SYSTEM_PATH.test(pathname)) return reference;
  let changed = false;
  for (const [rawField, rawValue] of [...url.searchParams]) {
    const decodedField = decodeReferencePart(rawField);
    const value = decodeReferencePart(rawValue);
    if (decodedField === null || value === null) return reference;
    const field = decodedField.toLowerCase();
    if (SENSITIVE_FIELD.test(field) || diagnosticContent(decodedField) || diagnosticContent(value)) return reference;
    if (internalField(field) || DIAGNOSTIC_FIELDS.has(field)) {
      url.searchParams.delete(rawField);
      changed = true;
    } else if (/[_-]|[a-z][A-Z]/.test(decodedField)
      || OPAQUE_URL_COMPONENT.test(field) || OPAQUE_URL_COMPONENT.test(value) || hasNetworkAddress(`${field} ${value}`)) {
      return reference;
    }
  }
  const fragment = decodeReferencePart(url.hash);
  if (fragment === null || hasNetworkAddress(fragment) || diagnosticContent(removeDiagnosticAssignments(fragment))) return reference;
  if (removeDiagnosticAssignments(fragment) !== fragment || OPAQUE_URL_COMPONENT.test(fragment)) {
    url.hash = ''; changed = true;
  }
  return changed ? url.toString() : text;
}

/** The UI guard uses the same structured-content and public-reference checks as the projection. */
export function containsDiagnosticContent(text: string): boolean {
  return text.split(/(https?:\/\/[^\s()]+)/gi).some((part) => /^https?:\/\//i.test(part)
    ? businessUrl(part, '') !== part
    : diagnosticContent(part) || INTERNAL_TOKEN.test(part) || NUMBERED_ROLE.test(part)
      || hasNetworkAddress(part) || SYSTEM_PATH.test(part) || ERROR_CODE.test(part));
}

const JSON_ARRAY_LITERAL = /\[\s*(?:["'{}\[\]]|-?\d+(?:\.\d+)?|true|false|null)(?:\s*,\s*(?:["'{}\[\]]|-?\d+(?:\.\d+)?|true|false|null))*\s*\]/i;
const BRACKETED_KEY_ASSIGN = /\b[a-z][a-z0-9_-]*(?:\[[a-z0-9_-]+\])+\s*[:=]/i;

/**
 * Recorded software task and goal titles routinely contain work-key prefixes
 * ("L4-NATIVE-52: ..."), bracket tags ("[P0]", "[单页前端]", "[SUPERSEDED]"),
 * component colons ("ChatPage: ...", "VikingKB：..."), and inline flag notes
 * ("Hints=Yes", "K=2", "OA_SAAS_MODE=0"). Keep blocking leaked JSON payloads,
 * sensitive fields, diagnostic records, private keys, and stack traces without
 * turning genuine engineering titles into "某项工作" / "A work item".
 */
function titleDiagnosticContent(text: string): boolean {
  return /[{}]|```|%[a-f0-9]{2}/i.test(text)
    || JSON_ARRAY_LITERAL.test(text)
    || BRACKETED_KEY_ASSIGN.test(text)
    || [...text.matchAll(/["']?\b([a-z][a-z0-9_-]*)["']?\s*([:：=])/gi)]
      .some(([full, field]) => {
        const quoted = full.startsWith('"') || full.startsWith("'");
        const lower = field.toLowerCase();
        return quoted
          || SENSITIVE_FIELD.test(field)
          || DIAGNOSTIC_FIELDS.has(lower)
          || internalField(lower);
      })
    || /\bBearer\s+\S+|-----BEGIN [A-Z ]*PRIVATE KEY-----|^\s*(?:Traceback\b|at\s+\S+\s*\([^\n]+:\d+)/im.test(text);
}

/** Recorded software names may discuss interfaces and error classes. Reuse the
 * credential, structured-payload and instance-identity checks for their data. */
export function containsNameDiagnostics(text: string): boolean {
  return text.split(/([a-z][a-z0-9+.-]*:\/\/[^\s()]+)/gi).some((part) => /^[a-z][a-z0-9+.-]*:\/\//i.test(part)
    ? businessUrl(part, '') !== part
    : titleDiagnosticContent(part) || INTERNAL_TOKEN.test(part) || NUMBERED_ROLE.test(part)
      || hasNetworkAddress(part) || [...part.matchAll(new RegExp(SYSTEM_PATH.source, 'g'))]
        .some(([path]) => /^(?:[A-Za-z]:\\|\/|~\/)/.test(path)));
}

// Reports sometimes include local setup instructions alongside a plain-language
// update. Keep whole business sentences, without presenting a test command as
// a step for the reader. Never use this filter to salvage a rejected payload.
const SETUP_ONLY = /^\s*(?:(?:start with|run|use)\s+(?:npm|pnpm|yarn)\s+(?:run\s+[\w:-]+|start)|open via computer-use|(?:本地)?预览(?:需要)?监听\s*\d{2,5}\s*端口)[。.!]?\s*$/iu;
const SETUP_REFERENCE = /\b(?:npm|pnpm|yarn)\s+(?:(?:run|exec)\s+[\w-]+|start)\b|\bcomputer-use\b|\blocalhost:\d{2,5}\b|监听\s*\d{2,5}\s*端口/giu;

function withoutSetup(text: string, zh: boolean): string {
  return text.split(/(?<=[。！？\n])|(?<=[.!?])(?=\s)/u)
    .filter((sentence) => !SETUP_ONLY.test(sentence))
    .join('')
    .replace(SETUP_REFERENCE, zh ? '本地操作' : 'the local operation')
    .replace(/(?<=[\p{L}\p{N}]) *[（(](\w+(?:\.\w+)+)[)）]/gu,
      (match, name: string) => Object.hasOwn(OPERATION_VOCABULARY, name) ? '' : match);
}

// Match whole references before dotted names. Keep surrounding scope, counts
// and negations in the reporter's own words.
const TEST_COMMAND = /`?\b(?:(?:npm|pnpm|yarn) +(?:run +)?test(?::[\w-]+)?|node +--test)\b(?: +[\w*./-]+\.[cm]?[jt]sx?\b)*`?/giu;
const SOURCE_FILE = /(?<![\w./\\-])`?(?:[\w.*-]+\/)*[\w.*-]+\.(?:[cm]?[jt]sx?|css|html|py|rs|go)\b(?!\/)`?/giu;
const PROSE_PATH = new RegExp(PATH_ROOT.source + /[^\s<>"'`,;!?，。！？、；）)]+(?<!\.)/.source, 'g');
const BRANCH_REFERENCE = /`?(?:(?:\bbranch +|分支 *)`?\w+(?:[-_/][\w.]+)+|\b(?:refs\/(?:heads|remotes)|origin|dev|feature|fix|hotfix|chore)\/[\w./-]+)\b(?:@[a-f0-9]{7,64})?`?/giu;
// Unqualified slash pairs may be ordinary business categories.
const WORKING_BRANCH = /`[a-z][\w-]*\/[a-z][\w-]+`|(?<=在 )[a-z][\w-]*\/[a-z]\w*(?:-\w+)+(?= *(?:开发|实现|修改|修复|提交|合并))/giu;

/** A check can carry a phase or other qualification after the command. */
export function testCommandWords(text: string, language: string): string {
  return text.replace(TEST_COMMAND, language.toLowerCase().startsWith('zh') ? '自动化测试' : 'Automated tests');
}

/** Preserve business prose and public references while removing internal diagnostic values. */
export function readableNarrative(text: string, language: string): string | null {
  // Diagnostic payloads stay in protected service history. A partial scrub of
  // structured content cannot establish that the remaining values are prose.
  const parts = text.split(/(https?:\/\/[^\s()]+)/gi);
  if (parts.some((part) => {
    if (/^https?:\/\//i.test(part)) return false;
    const prose = removeDiagnosticAssignments(part);
    return DIAGNOSTIC_RECORD.test(prose) || hasNetworkAddress(prose) || diagnosticContent(prose);
  })) return null;
  const zh = language.toLowerCase().startsWith('zh');
  const record = zh ? '相关记录' : 'the related record';
  const file = zh ? '相关文件' : 'the related file';
  const testFile = zh ? '测试文件' : 'the test file';
  const branch = zh ? '开发分支' : 'the development branch';
  const result = parts.map((part) => {
    if (/^https?:\/\//i.test(part)) return businessUrl(part, record);
    const redacted = testCommandWords(removeDiagnosticAssignments(part), language)
      .replace(SOURCE_FILE, (path) => /\btests?\/|\.(?:test|spec)\./i.test(path) ? testFile : file)
      .replace(PROSE_PATH, file)
      .replace(BRANCH_REFERENCE, (ref) => /(?:refs\/heads|origin)\/(?:main|master)(?=@|`|$)/.test(ref)
        ? (zh ? '主线' : 'the main branch') : branch)
      .replace(WORKING_BRANCH, branch)
      .replace(new RegExp(INTERNAL_TOKEN.source, 'gi'), record)
      .replace(new RegExp(NUMBERED_ROLE.source, 'gi'), record)
      .replace(new RegExp(ERROR_CODE.source, 'gi'), zh ? '处理问题' : 'a processing issue');
    return readableSentence(withoutSetup(redacted, zh), language);
  }).join('').trim();
  const content = result.replaceAll(record, '').replaceAll(file, '').replaceAll(testFile, '').replace(/[^\p{L}\p{N}]+/gu, '');
  return content ? result : null;
}
