import { parse, type ParserOptions } from '@babel/parser';
import type { SymbolRef } from '../model.js';

export const typedFile = /\.[cm]?tsx?$/i;
export type NamedFunction = { name: string; line: number; end: number };
export type Unit = { file: string; text: string; functions: NamedFunction[] };
type Node = { type: string; loc?: { start: { line: number }; end: { line: number } } | null } & Record<
  string,
  unknown
>;

const functions = new Set([
  'FunctionDeclaration',
  'FunctionExpression',
  'ArrowFunctionExpression',
  'ObjectMethod',
  'ClassMethod',
  'ClassPrivateMethod',
]);
const isNode = (value: unknown): value is Node =>
  typeof value === 'object' && value !== null && typeof (value as Node).type === 'string';
const identifier = (value: unknown) =>
  isNode(value) && value.type === 'Identifier' ? (value['name'] as string) : undefined;

/** The name a profiler gives this function: its own, or that of what it is assigned to. */
function functionName(node: Node, parent: Node | undefined) {
  const key = node['computed'] ? undefined : identifier(node['key']);
  if (node.type === 'FunctionDeclaration' && node['id']) return identifier(node['id']);
  if (node.type === 'ClassPrivateMethod') return '#' + identifier((node['key'] as Node)['id']);
  if (node.type.endsWith('Method')) return key;
  if (parent?.type === 'VariableDeclarator' && identifier(parent['id'])) return identifier(parent['id']);
  if ((parent?.type === 'ClassProperty' || parent?.type === 'ObjectProperty') && !parent['computed']) {
    const name = identifier(parent['key']);
    if (name) return name;
  }
  const left = parent?.type === 'AssignmentExpression' ? parent['left'] : undefined;
  if (isNode(left) && left.type === 'MemberExpression' && !left['computed']) {
    const name = identifier(left['property']);
    if (name) return name;
  }
  return node.type === 'FunctionExpression' ? identifier(node['id']) : undefined;
}

export function parseUnit(file: string, text: string): Unit {
  const plugins: NonNullable<ParserOptions['plugins']> = ['decorators-legacy'];
  if (typedFile.test(file)) plugins.push('typescript');
  if (/\.[jt]sx$|\.[cm]?js$/i.test(file)) plugins.push('jsx');
  const tree = parse(text, {
    sourceFilename: file,
    sourceType: 'unambiguous',
    plugins,
    allowReturnOutsideFunction: true,
  });
  const found: NamedFunction[] = [];
  // A list instead of recursion: generated files can be nested deeper than the stack.
  const open: [Node, Node | undefined][] = [[tree.program as unknown as Node, undefined]];
  while (open.length) {
    const [node, parent] = open.pop()!;
    if (functions.has(node.type) && node.loc) {
      const name = functionName(node, parent);
      if (name) found.push({ name, line: node.loc.start.line, end: node.loc.end.line });
    }
    for (const [key, value] of Object.entries(node)) {
      if (key === 'loc' || key.endsWith('Comments')) continue;
      for (const child of Array.isArray(value) ? value : [value])
        if (isNode(child)) open.push([child, node]);
    }
  }
  return { file, text, functions: found.sort((a, b) => a.line - b.line) };
}

export function findFunction(unit: Unit, ref: SymbolRef) {
  const name = ref.name.split('.').at(-1);
  const all = unit.functions.filter((node) => node.name === name);
  const extent = all.filter((fn) => fn.line <= ref.line && fn.end >= ref.line);
  if (extent.length === 1) return extent[0];
  if (!ref.line && all.length === 1) return all[0];
  return all.length === 1 && Math.abs(all[0]!.line - ref.line) <= 2 ? all[0] : undefined;
}
