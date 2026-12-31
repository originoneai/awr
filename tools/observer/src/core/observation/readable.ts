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

// Distinguish a public filter example from a diagnostic assignment. Never
// promote arbitrary values to public text or interpret parameters in a URL.
const FILTER_EXAMPLE = /\?(?:status|state)=/i;
const FILTER_OPTION = /(?<![\w.&?-])\??(status|state)=(new|draft|open|active|pending|approved|rejected|cancelled|closed|resolved|completed|archived|inactive|enabled|disabled)(?=$|[\s,;，、；。！？）)]|[.!?](?:\s|$))/gi;
const COLLECTION_QUERY = /\bGET +\/api\/(?:v\d+\/)?([a-z][a-z0-9-]*)(?=$|[\s，。；]|\?(?:status|state)=)/g;

// Only translate an entire empty template. A populated query, a second
// endpoint or an extra assignment could change the scope of an instruction.
const HTTP_ENDPOINT = /\b(?:GET|HEAD|PUT|PATCH|POST|DELETE|OPTIONS)\s+(?:https?:\/\/|\/)\S+/iu;
const FILTER_TEMPLATE = /(?<![\w./-])GET +\/api\/(?:v\d+\/)?([a-z][a-z0-9-]*)\?([a-z]+)=(?:(?:…|\.{3})(?=$|[\s,;，、；。！？）)]|[.!?](?:\s|$))|(?=$|[，。；]))/;
const SIMPLE_QUERY = /(?<![\w./-])GET +\/api\/(?:v\d+\/)?([a-z][a-z0-9-]*)(?=$|[\s，。；]|[.,;](?:\s|$))/;
const FILTER_NAMES = new Map([
  ['owner', ['负责人筛选', 'the owner filter']],
  ['assignee', ['负责人筛选', 'the assignee filter']],
  ['priority', ['优先级筛选', 'the priority filter']],
  ['status', ['状态筛选', 'the status filter']],
  ['state', ['状态筛选', 'the state filter']],
  ['q', ['关键词筛选', 'the keyword filter']],
]);

function queryTemplate(text: string): RegExp | null {
  if (FILTER_TEMPLATE.test(text)) return FILTER_TEMPLATE;
  return !FILTER_EXAMPLE.test(text) && SIMPLE_QUERY.test(text) ? SIMPLE_QUERY : null;
}

function filterExampleWords(text: string, zh: boolean): string | null {
  const template = queryTemplate(text)?.exec(text);
  if (template) {
    const [, collection, field] = template;
    const name = field ? FILTER_NAMES.get(field) : ['查询', 'the query'];
    if (!name) return null;
    const before = text.slice(0, template.index);
    const after = text.slice(template.index + template[0].length);
    // Keep a translated phrase in the surrounding report's language.
    const chinese = zh || /\p{Script=Han} *$/u.test(before) || /^ *[，。；]?\p{Script=Han}/u.test(after);
    const prose = chinese
      ? before.replace(/(?<=\p{Script=Han}) +$/u, '') + name[0] + after.replace(/^ +(?=\p{Script=Han})/u, '')
      : before + name[1] + after;
    return filterCounts(prose, collection, chinese);
  }
  if (!FILTER_EXAMPLE.test(text)) return text;
  const requests = new Set<string>();
  const fields = new Set<string>();
  let collection = '';
  const example = text.replace(COLLECTION_QUERY, (request, name: string, offset: number) => {
    requests.add(request);
    collection = name;
    return text[offset + request.length] === '?' ? '' : zh ? '查询' : 'the query';
  }).replace(FILTER_OPTION, (_, field: string, option: string) => {
    fields.add(field.toLowerCase());
    return (zh ? '状态 ' : 'status ') + option;
  });
  // Collapsing two queries into the same label, or dropping only the
  // unrecognized half of a condition, can change a reviewer's decision.
  if (requests.size > 1 || fields.size !== 1 || /\b(?:status|state)\s*=/i.test(example)
    || diagnosticContent(example)) return null;
  return collection ? filterCounts(example, collection, zh) : example;
}

function filterCounts(example: string, collection: string, zh: boolean): string {
  // Translate counts only after checking the original fields for diagnostics.
  // Unrelated properties (for instance the length of a title) aren't counts.
  return example.split(/(?<=[。！？；;\n])|(?<=[.!?])(?=\s)/u).map((sentence) => {
    const counts = sentence.replace(/(?<![\w.])([a-z][a-z0-9]*)\.length\b(?!\.\w|\()/g,
      (ref, name: string) => name === collection ? (zh ? '匹配条数' : 'the matching count') : ref);
    return zh && counts !== sentence ? counts.replace(/(?<![\w.])total\b(?!\.\w)/g, '总数') : counts;
  }).join('');
}

function removeDiagnosticAssignments(text: string): string {
  return text.replace(/["']?\b([a-z][a-z0-9_]*)["']?\s*([:：=])\s*("[^"\n]*"|'[^'\n]*'|[^\s,;，；。！？]+)/gi,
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

const LOCAL_PREVIEW = /本机 +(\d{2,5}) +(?=试用|预览|实测|联调)/gu;
const REVIEW_TARGET = /(?:复核|代码审查|合并提交) +([a-f0-9]{7,64})(?=$|[，。；、])/giu;

// Distinct targets must not turn into the same label in a restriction.
function distinctTargets(text: string, pattern: RegExp): boolean {
  return new Set(Array.from(text.matchAll(pattern), (match) => match[1].toLowerCase())).size > 1;
}

function withoutSetup(text: string, zh: boolean): string {
  return text.split(/(?<=[。！？\n])|(?<=[.!?])(?=\s)/u)
    .filter((sentence) => !SETUP_ONLY.test(sentence))
    .join('')
    .replace(LOCAL_PREVIEW, '本机')
    .replace(SETUP_REFERENCE, zh ? '本地操作' : 'the local operation')
    .replace(/(?<=[\p{L}\p{N}]) *[（(](\w+(?:\.\w+)+)[)）]/gu,
      (match, name: string) => Object.hasOwn(OPERATION_VOCABULARY, name) ? '' : match);
}

// Match whole references before dotted names. Keep surrounding scope, counts
// and negations in the reporter's own words.
const TEST_COMMAND = /`?\b(?:(?:npm|pnpm|yarn) +(?:run +)?test(?::[\w-]+)?|node +--test)\b(?: +[\w*./-]+\.[cm]?[jt]sx?\b)*`?/giu;
const SOURCE_FILE = /(?<![\w./\\-])`?(?:[\w.*-]+\/)*[\w.*-]+\.(?:[cm]?[jt]sx?|css|html|py|rs|go)\b(?!\/)`?/giu;
const FILE_LIST = new RegExp(SOURCE_FILE.source
  + '(?:[ \\t]*(?:[,、，](?:[ \\t]+and\\b)?|[与和及]|\\band\\b)[ \\t]*' + SOURCE_FILE.source + ')*', 'giu');
const PROSE_PATH = new RegExp(PATH_ROOT.source + /[^\s<>"'`,;!?，。！？、；）)]+(?<!\.)/.source, 'g');
const BRANCH_REFERENCE = /`?(?:(?:\bbranch +|(?:开发)?分支 *)`?\w+(?:[-_/][\w.]+)+|\b(?:refs\/(?:heads|remotes)|origin|dev|feature|fix|hotfix|chore)\/[\w./-]+)\b`?(?: *@ *`?[a-f0-9]{7,64}\b`?)?/giu;
const BRANCH_CANDIDATE = /(?<![\w./-])`?[a-z][\w-]*\/[a-z][\w-]*\b`?(?: *@ *`?([a-f0-9]{7,64})\b`?)?/giu;
const REVISION = /(?:(\b(?:commit|revision|baseline|(?:main|master)(?: +SHA)?)|基线|分支|主线|共同祖先|代码版本|接口版本?|试用版|提交号) +)?(?<![\w./-])([a-f0-9]{7,64})\b(?![/-]|\.\w)/giu;
const TASK_REFERENCE = /(任务|工作项|认领|接手|接受|\btask|\bwork item|\bclaim) +(?:[a-z]\w*-){2,}([a-f0-9]{7,64})\b(?![/-]|\.\w)/giu;

// Count only explicitly listed files. Alternatives and separate clauses keep their own predicates.
function sourceFileWords(text: string, zh: boolean, file: string, testFile: string): string {
  if (!/[\p{L}\p{N}]/u.test(text.replace(FILE_LIST, ''))) return text.replace(FILE_LIST, file);
  return text.replace(FILE_LIST, (list) => {
    const files = [...new Set(list.replaceAll('`', '').match(SOURCE_FILE))];
    const tests = files.filter((path) => /\btests?\/|\.(?:test|spec)\./i.test(path)).length;
    if (files.length === 1) return tests ? testFile : file;
    const code = files.length - tests;
    if (list.includes('*')) {
      if (!tests) return zh ? '代码文件' : 'source files';
      if (!code) return zh ? '测试文件' : 'test files';
      return zh ? '代码和测试文件' : 'source and test files';
    }
    return [
      code && (zh ? `${code} 个代码文件` : `${code} source file${code === 1 ? '' : 's'}`),
      tests && (zh ? `${tests} 个测试文件` : `${tests} test file${tests === 1 ? '' : 's'}`),
    ].filter(Boolean).join(zh ? '和 ' : ' and ');
  });
}

const EDITION_REVISION = /(第 *[零〇一二三四五六七八九十百千两\d]+ *版|\b(?:release|version|edition) +v?\d+(?:\.\d+)*) +`?(?:[a-f0-9]{40}|[a-f0-9]{64})\b(?![/-]|\.\w)`?(?: +(?=\p{Script=Han}))?/giu;
const RECEIPT_REFERENCE = new RegExp(/(交接|交付|集成|(?:约定|范围|需求|方案)确认|检查点|执行结算|\b(?:handoff|delivery|integration|confirmation|checkpoint|execution settlement)) +`?(?=[0-7]\d)/.source
  + ULID.source + /`?(?: +(?=\p{Script=Han}))?/u.source, 'giu');
const NAMED_WORKSPACE = /(?:(?<=\p{Script=Han}) +)?(?<![\w.:-])(?:`[a-z0-9][\w.:-]{0,127}`|(?=[\w.:-]{1,126}[._:-])[a-z0-9][\w.:-]{1,126}\w) *[（(] *`?independent_workspace_v\d+`? *[）)]/giu;

// A bare generated location may be mentioned without the workspace policy.
// Match only locative prose, leaving the same reference intact in an order or title.
const LOCATION_REFERENCE = /(在|于|\bworkspace) +`?[a-z][\w-]{0,63}-(?=[0-9a-f]*[a-f])[0-9a-f]{16,64}-[a-z][\w-]{0,31}\b`?(?: +(?=\p{Script=Han}))?/giu;

// An edition or event already identifies the subject. Keep the surrounding action and its outcome.
function reportReferences(text: string, zh: boolean): string {
  return text
    .replace(EDITION_REVISION, '$1')
    .replace(RECEIPT_REFERENCE, '$1')
    .replace(NAMED_WORKSPACE, zh ? '独立工作区' : 'the independent workspace')
    .replace(LOCATION_REFERENCE, (_, label: string) => label === '在' || label === '于'
      ? label + '指定位置' : 'the designated workspace')
    .replace(/\bindependent_workspace_v\d+\b/giu, zh ? '独立工作区' : 'independent workspace');
}

// A slash pair can also be a business category. Keep context within the same
// sentence, and leave ordinary dates and order numbers alone.
function branchInContext(ref: string, revision: string | undefined, offset: number, text: string): boolean {
  if (revision) return /[a-f]/i.test(revision);
  if (ref.startsWith('`') && ref.endsWith('`')) return true;
  const before = text.slice(Math.max(0, offset - 12), offset);
  if (!ref.includes('-') || !/(?:在|到|至|基于|\bon|\bto) *$/iu.test(before)) return false;
  const after = text.slice(offset + ref.length, offset + ref.length + 80).split(/[。！？；.!?;\n]/u, 1)[0];
  return /^ *(?:开发|实现|修复)/u.test(after)
    || /(?:开发|代码|试用|远程|远端|本地)分支(?!机构)|远端版本|\b(?:git|commit|branch(?! +office))\b/iu.test(after);
}

function revisionWords(ref: string, label: string | undefined, id: string, offset: number, text: string, zh: boolean): string {
  if (!/[a-f]/i.test(id) || !/\d/.test(id)) return ref;
  if (label && /^(?:main|master)\b/i.test(label)) return zh ? '主线版本' : 'the main revision';
  if (label) return label;
  const before = text.slice(Math.max(0, offset - 32), offset);
  const after = text.slice(offset + ref.length, offset + ref.length + 32);
  if (/^ *快进/u.test(after)) return zh ? '原版本' : 'the previous revision';
  if (/快进(?:至|到) *$/u.test(before)) return zh ? '目标版本' : 'the target revision';
  if (/\b(?:main|master|HEAD) +(?:仍为|保持|is|at) *$/iu.test(before)) return zh ? '当前版本' : 'the current revision';
  if (/\b(?:main|master) +SHA(?:-256)? *(?:为|is) *$/iu.test(before)) return zh ? '该版本' : 'the referenced revision';
  if (/(?:分支|\bbranch) *的 *$/iu.test(before)) return zh ? '该版本' : 'the referenced revision';
  if (/(?:开发基于|(?:新|旧|前|当前)版(?:本)?(?:从|基于)) *$/u.test(before)) return zh ? '基础版本' : 'the base revision';
  return ref;
}

// Task keys and reservations can resemble product codes and commercial leases.
// Require a work reference or a responsibility change before replacing them.
function responsibilityWords(text: string, zh: boolean): string {
  return text.replace(TASK_REFERENCE, (ref, lead: string, suffix: string, offset: number) => {
    if (!/[a-f]/i.test(suffix) || !/\d/.test(suffix)) return ref;
    if (/^(?:任务|工作项|task|work item)$/i.test(lead)) return lead;
    const after = text.slice(offset + ref.length, offset + ref.length + 64).split(/[。！？；.!?;\n]/u, 1)[0];
    if (lead === '接受' && !/任务|工作区|分支/u.test(after)) return ref;
    return lead + (zh ? ' 相关任务' : ' the related task');
  })
    .replace(/释放(?:本项|该项|(?:当前|本项|该)?(?:任务|工作项|执行))的?租约/gu, zh ? '交还这项工作的处理权' : 'release the task reservation')
    .replace(/(?:任务|执行)租约|(?:有效|已过期)(?:的)?租约(?=和执行准入)/gu,
      (term) => term.replace(/(?:任务|执行)?租约/u, '任务处理权'))
    .replace(/执行准入/gu, '执行许可')
    .replace(/\b(?:task|execution) lease\b/giu, zh ? '任务保留期限' : 'task reservation');
}

function reviewTargets(text: string): string {
  return text.replace(REVIEW_TARGET, (ref, id: string) =>
    /[a-f]/i.test(id) && /\d/.test(id) ? ref.replace(id, '该版本') : ref);
}

function testCommandWords(text: string, zh: boolean): string {
  return text.replace(TEST_COMMAND, zh ? '自动化测试' : 'Automated tests');
}

/** Shared words for checks, output labels and prose. Apply only after raw-content admission. */
function verificationWords(text: string, zh: boolean): string {
  const codeCheck = /\b(?:git|SHA-256)\b|逐字节/iu.test(text);
  return text
    .replace(/\b(?:main|master) +SHA(?:-256)?\b/giu, zh ? '主线版本' : 'the main revision')
    .replace(/\b(?:main|master)\b/giu, (name, offset: number, source: string) => {
      const before = source.slice(Math.max(0, offset - 16), offset);
      const after = source.slice(offset + name.length, offset + name.length + 32);
      const branch = /(?:本地|远端|远程|基于|修改|改动|合入|确认) *$/u.test(before)
        || /^ +(?:保持|仍为) +(?:当前版本|the current revision)/u.test(after);
      return branch ? (zh ? '主线' : 'the main branch') : name;
    })
    .replace(/\b(?:git +)?diff +--check\b/giu, zh ? '改动格式检查' : 'Change formatting check')
    .replace(/\bgit +merge-base +--is-ancestor\b/giu, zh ? '版本继承关系检查' : 'Version ancestry check')
    .replace(/\bgit +ls-remote\b/giu, zh ? '远端版本查询' : 'Remote version lookup')
    .replace(/\bGit blob\b/g, zh ? '库内文件内容' : 'stored file contents')
    .replace(/\bGit\b(?! +v?\d)/g, zh ? '代码库' : 'the repository')
    .replace(/\bSHA-256\b/giu, zh ? '文件校验值' : 'file checksum')
    .replace(/(?<![\p{L}\p{N}])清单摘要|(?<=和)清单摘要/gu,
      (term) => codeCheck ? (zh ? '文件列表校验值' : 'file list checksum') : term);
}

// Mixed case and parentheses alone can be a product name and its region.
const FUNCTION_CALL = /\b(?:\w+\( *\)|(?:\w+_\w+|\w+(?:[.:]+\w+)+|[a-z]\w*(?=\([^()\n]*[,"'\x60]))\([^()\n]*\))/u;
const TEST_RUNNER = /\b(?:cargo +(?:test|check|clippy)(?: +-p +[\w-]+)?|python3? +-m +(?:unittest|pytest)|pytest|vitest +run|playwright +test|(?:npx|pnpm +exec) +(?:jest|vitest(?: +run)?|tsc)|go +test)\b/u;
const SCRIPT_COMMAND = /\b(?:(?:npm|pnpm|yarn) +(?:(?:run|exec) +(?!test\b)[\w:-]+|(?:run +)?test(?::[\w-]+)?(?= +-))|node +--test\b(?=[^\n]* +-))/u;
const GIT_COMMAND = /\bgit +(?:-C|add|branch|checkout|clone|commit|fetch|log|merge(?!-base +--is-ancestor\b)|pull|push|rebase|reset|rev-parse|show|status|switch|worktree|diff(?! +--check\b))\b/u;
const GIT_OUTPUT = /^(?:HEAD (?:is now at|->)|diff --git |@@ -\d|[a-f\d]{7,64}\.\.\.?[a-f\d]{7,64}\b)/iu;
const LOG_LINE = /^(?:\[?(?:DEBUG|INFO|TRACE|WARN|ERROR|FATAL)\]?(?=[: ]|$)|(?:PASS|FAIL)(?= +\S+\.[a-z]+\b))/u;
const COMMAND_ARGUMENT = /^(?:--?[\w-]*|HEAD|origin|main|master|->|link|[a-f\d]{7,64}|[\w*./-]+\.[cm]?[jt]sx?)$/u;
const CHECK_ONLY = new RegExp('^(?:' + TEST_COMMAND.source
  + '|git +(?:diff +--check|merge-base +--is-ancestor|ls-remote))$', 'iu');
const NARRATIVE_URL = /(https?:\/\/[^\s()。！？；]+)/gi;

// Omit only a standalone detail. If prose and a command share a sentence,
// dropping that sentence could turn a conditional decision into approval.
function businessSentences(text: string): string | null {
  const kept: string[] = [];
  for (const sentence of text.split(/(?<=[。！？；;\n])|(?<=[.!?])(?=\s)/u)) {
    const body = sentence.trim().replace(NARRATIVE_URL, 'link').replace(/[。！？；;.!?]$/u, '');
    if (SETUP_ONLY.test(body) || CHECK_ONLY.test(body)) continue;
    const detail = FUNCTION_CALL.exec(body) ?? TEST_RUNNER.exec(body) ?? SCRIPT_COMMAND.exec(body)
      ?? GIT_COMMAND.exec(body) ?? GIT_OUTPUT.exec(body) ?? LOG_LINE.exec(body);
    if (detail) {
      const before = body.slice(0, detail.index).trim();
      const after = body.slice(detail.index + detail[0].length).trim();
      if (before && !/^(?:run|check|执行|运行|[$>])$/iu.test(before)) return null;
      if (after && !after.split(/\s+/u).every((arg) => COMMAND_ARGUMENT.test(arg))) return null;
      continue;
    }
    // A bare protocol name or internal reference conveys no business fact.
    const words = body.replace(MACHINE_NAME, '').replace(ULID, '').replace(UUID, '').replace(LONG_HEX, '')
      .replace(new RegExp(INTERNAL_TOKEN.source, 'gi'), '');
    if (!sentence.trim() || /[\p{L}\p{N}]/u.test(words)) kept.push(sentence);
  }
  return kept.join('');
}

// Check the original value first. A label must remain plain text or require
// only the same explicit verification terms used in the narrative.
export function readableReportLabel(raw: string, language: string): string | null {
  const zh = language.toLowerCase().startsWith('zh');
  if (CHECK_ONLY.test(raw) && !containsDiagnosticContent(raw)) return verificationWords(testCommandWords(raw, zh), zh);
  const projected = readableNarrative(raw, language);
  if (projected === raw || projected === null) return projected;
  const prose = reviewTargets(testCommandWords(raw, zh));
  return !containsDiagnosticContent(raw) && projected === verificationWords(prose, zh) ? projected : null;
}

// A single relative source location can precede an independent review note.
// Admit only complete, plain sentences after it. Never strip a second location
// or a diagnostic clause from the note itself.
const REVIEW_LOCATION = /^(?:[\w-]+\/)+[\w-]+(?:\.[\w-]+)*\.(?:[cm]?[jt]sx?|css|html|py|rs|go):[1-9]\d{0,7} +/iu;
const REVIEW_SENTENCES = /^\p{L}(?:[\p{L}\p{M}\p{N} ,;'()?!，、；。！？（）“”‘’]|\.(?= ))+[。！？.!?]$/u;
const REVIEW_COMMAND = /\b(?:npm|pnpm|npx|yarn|node|python3?|cargo|git|curl|wget|sudo|echo|bash|sh|zsh|powershell|docker|podman|kubectl|ssh)\b/iu;
const REVIEW_DIAGNOSTIC = /\b(?:https? +\d{3}|sha(?:1|256)?|debug|traceback|errno|syscall|unauthorized)\b/iu;
const REVIEW_AUTH = /\b(?:basic +[a-z0-9]{8,}|bearer|authorization|cookies?|credentials?|(?:access|refresh|auth|session)?tokens?)\b|授权头|认证头|令牌|凭据/iu;
const REVIEW_SECRET = /\b(?:(?:api|access|private|signing) *keys?|(?:client)?secrets?|passphrases?|passwd|pwd|(?:access|login|verification|security|one *time|recovery) *codes?|(?:pin|otp)s?\d*)\b|口令|密钥|秘钥|(?:验证|动态|登录|安全|授权|恢复)码/iu;
// A validation finding must be plain prose throughout, including any follow-up
// sentence. Reject values, digits, quotes and input descriptions anywhere in it.
const PASSWORD_TERM = /密 *[码碼]|pass *(?:word|code)/iu;
const PASSWORD_PROSE = /^(?:[\p{Script=Han}，、；]+[。！？]|[A-Z]?[a-z]+(?:[ ,;]+[A-Z]?[a-z]+)*[.!?])$/u;
const PASSWORD_DETAIL = /\p{N}|[零一二三四五六七八九十]{2,}|(?:输|填|键|录)入|填写|粘贴|值|内容|文本|明文|字符|实际|示例|样例|\b(?:inputs?|values?|entries|entry|contents?|text|strings?|examples?|samples?|data|actual|supplied|provided|entered|typed)\b/iu;
const PASSWORD_CHECK = /密码(?:校验|验证|检查)(?=未|失败|缺失|异常)|\bpassword (?:validation|checks?) (?=failed\b|fails\b|is missing\b)/giu;
const PASSWORD_CATEGORY = /(?:放行|接受|拒绝|拦截)(?:弱|无效|过短的?)?密码(?=[。！？；，或且并])|\b(?:short|weak|invalid|empty|blank) passwords?(?=[.,;!?])/giu;

function unsafePasswordReview(text: string): boolean {
  if (!PASSWORD_TERM.test(text)) return false;
  if (!text.split(/(?<=[。！？.!?]) */u).every((sentence) => PASSWORD_PROSE.test(sentence))) return true;
  // Only a description of absent input carries no value. These substitutions
  // are for classification only and never alter the displayed finding.
  const rest = text.replace(/空白?输入(?=[，。！？、；])/gu, ' ')
    .replace(PASSWORD_CHECK, ' ').replace(PASSWORD_CATEGORY, ' ');
  return PASSWORD_DETAIL.test(rest) || PASSWORD_TERM.test(rest);
}

function plainLocatedReview(text: string): boolean {
  return REVIEW_SENTENCES.test(text) && !REVIEW_COMMAND.test(text) && !REVIEW_DIAGNOSTIC.test(text)
    && !REVIEW_AUTH.test(text) && !REVIEW_SECRET.test(text) && !unsafePasswordReview(text)
    && ![...text.matchAll(REVISION)].some(([, , id]) => /[a-f]/i.test(id) && /\d/.test(id));
}

// Review notes can mix instructions with copied diagnostic output. Only show
// a self-contained explanation: removing a clause could reverse a restriction.
export function readableReviewReason(value: unknown, language: string): string | null {
  if (typeof value !== 'string') return null;
  const raw = value.trim();
  const location = REVIEW_LOCATION.exec(raw);
  const text = location ? raw.slice(location[0].length) : raw;
  if (location && !plainLocatedReview(text)) return null;
  const systemError = /\b(?:errno|syscall)\s*(?:[:=]|-?\d)|\bE(?:[A-Z0-9_]{3,}(?=:)|ACCES|PERM|NOENT|ADDRINUSE|CONN[A-Z]+|TIMEDOUT)\b/u;
  if (!text || HTTP_ENDPOINT.test(text) || systemError.test(text)) return null;
  const prose = /https?:\/\//i.test(text) ? text : filterExampleWords(text, language.toLowerCase().startsWith('zh'));
  return prose && readableReportLabel(prose, language);
}

// Waits can quote a workspace declaration and a pair of versioned branches.
// Keep the restriction and its subject together, including negative conditions.
function waitReferences(text: string, zh: boolean): string {
  return text
    .replace(/\bworkspace_id(?: +(?:为|是|is))? +`?[a-z0-9]+[._:-][\w.:-]*\w\b`?/giu,
      zh ? '工作区已指定' : 'the workspace is specified')
    .replace(/\bworkspace_id\b/giu, zh ? '工作区' : 'workspace')
    .replace(/\bscope_paths\b/giu, zh ? '变更范围' : 'files in scope')
    .replace(/(?<![\w./-])`?(?:[\w.-]+\/)+[\w.-]+\.mdx?\b`?/giu, zh ? '相关文档' : 'the document')
    .replace(/(改动?|推送到|合入|写入) *(?:main|master)\b/gu, zh ? '$1主线' : '$1 the main branch')
    .replace(/\b([a-z][\w-]*\/[a-z][\w-]*) +([a-f0-9]{7,64})\b(?![/-]|\.\w)/giu,
      (ref, branch: string, revision: string, offset: number, source: string) => {
        if (!/[a-f]/i.test(revision) || !/\d/.test(revision)) return ref;
        const sentence = source.slice(0, offset).split(/[。！？；.!?;\n]/u).pop();
        if (!/^(?:origin|dev|feature|fix|hotfix|chore)\//i.test(branch)
          && !/\b(?:merge_no_ff|branch|commit|revision)\b|分支|合并|提交/iu.test(sentence ?? '')) return ref;
        if (/^origin\/(?:main|master)$/i.test(branch)) return zh ? '主线版本' : 'the main revision';
        return zh ? '开发版本' : 'the development revision';
      })
    .replace(/\bmerge_no_ff\b/giu, zh ? '保留合并记录' : 'merge with a separate record');
}

export function readableWaitText(text: string, language: string): string | null {
  return projectNarrative(text, language, true);
}

/** Preserve business prose and public references while removing internal diagnostic values. */
export function readableNarrative(text: string, language: string): string | null {
  return projectNarrative(text, language, false);
}

function projectNarrative(text: string, language: string, wait: boolean): string | null {
  // Diagnostic payloads stay in protected service history. A partial scrub of
  // structured content cannot establish that the remaining values are prose.
  const zh = language.toLowerCase().startsWith('zh');
  // Check the whole report before splitting out links. A second endpoint
  // on the other side of a link can refer to a different collection.
  if (distinctTargets(text, LOCAL_PREVIEW) || distinctTargets(text, REVIEW_TARGET)) return null;
  const template = queryTemplate(text);
  if (template && HTTP_ENDPOINT.test(text.replace(template, ''))) return null;
  const parts: string[] = [];
  for (const part of text.split(NARRATIVE_URL)) {
    if (/^https?:\/\//i.test(part)) {
      parts.push(part);
      continue;
    }
    // An extra condition must never disappear during assignment cleanup.
    if (template && diagnosticContent(part.replace(template, ''))) return null;
    const prose = filterExampleWords(part, zh);
    if (prose === null) return null;
    parts.push(removeDiagnosticAssignments(prose));
  }
  if (parts.some((part) => {
    if (/^https?:\/\//i.test(part)) return false;
    // A log level at the start of a line is not a payload. Still check the
    // entire line for sensitive fields before dropping it from the narrative.
    const prose = part.replace(/^[ \t]*\[(DEBUG|INFO|TRACE|WARN|ERROR|FATAL)\](?=\s)/gm, '$1');
    return DIAGNOSTIC_RECORD.test(prose) || hasNetworkAddress(prose) || diagnosticContent(prose);
  })) return null;
  const record = zh ? '相关记录' : 'the related record';
  const file = zh ? '相关文件' : 'the related file';
  const testFile = zh ? '测试文件' : 'the test file';
  const branch = zh ? '开发分支' : 'the development branch';
  const sentences = businessSentences(parts.join(''));
  if (!sentences) return null;
  const result = sentences.split(NARRATIVE_URL).map((part) => {
    if (/^https?:\/\//i.test(part)) return businessUrl(part, record);
    const prose = reviewTargets(testCommandWords(wait ? waitReferences(part, zh) : part, zh));
    const redacted = sourceFileWords(reportReferences(prose, zh), zh, file, testFile)
      .replace(PROSE_PATH, file)
      .replace(BRANCH_REFERENCE, (ref) => /(?:refs\/heads|origin)\/(?:main|master)(?= *@|`|$)/.test(ref)
        ? (zh ? '主线' : 'the main branch') : branch)
      .replace(BRANCH_CANDIDATE, (ref, id, offset, text) => branchInContext(ref, id, offset, text) ? branch : ref)
      .replace(REVISION, (ref, label, id, offset, text) => revisionWords(ref, label, id, offset, text, zh))
      .replace(new RegExp(INTERNAL_TOKEN.source, 'gi'), record)
      .replace(new RegExp(NUMBERED_ROLE.source, 'gi'), record)
      .replace(new RegExp(ERROR_CODE.source, 'gi'), zh ? '处理问题' : 'a processing issue');
    const words = verificationWords(responsibilityWords(redacted, zh), zh);
    return readableSentence(withoutSetup(words, zh), language);
  }).join('').trim();
  const content = result.replaceAll(record, '').replaceAll(file, '').replaceAll(testFile, '').replace(/[^\p{L}\p{N}]+/gu, '');
  return content ? result : null;
}
