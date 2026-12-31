import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { basename, join } from 'node:path';
import { recheckLabel } from './calibration.js';
import { findings } from './findings.js';
import { outputWarnings, usedLibraries } from './insights.js';
import { limitText } from './limits.js';
import { measuredRows, quantity } from './measurements.js';
import { commandLabel, replayLabel, symbolId } from './meta.js';
import type { Attempt, Finding, Session } from './model.js';
import { distribution, distributionStyle } from './report-timing.js';
import { atomic, clean } from './system.js';

const esc = (x: unknown) =>
  clean(String(x))
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
const ms = (seconds: number) => (seconds * 1000).toFixed(1) + ' ms';
const pct = (n: number) => (n * 100).toFixed(1) + '%';
const style = `
:root{color-scheme:dark;--text:#f4f1ed;--muted:#a19f9d;--line:#343332;--orange:#ff7448;--green:#73e0b7}
*{box-sizing:border-box}body{margin:0 auto;padding:32px 5vw 80px;max-width:1260px;background:#141516;color:var(--text);font:15px/1.5 system-ui,sans-serif}
header,section>div:first-child,.row{display:flex;align-items:center;justify-content:space-between;gap:14px;flex-wrap:wrap}
header{padding-bottom:22px;border-bottom:1px solid var(--line);font-size:18px;font-weight:650;letter-spacing:-.7px}b.logo{color:var(--orange);font-size:23px}
code,.label,small,th,button,td{font:13px/1.5 ui-monospace,Consolas,monospace}
code{overflow-wrap:anywhere}small,th,.label,p{color:var(--muted)}small,.label,th{font-size:12px;letter-spacing:1px;text-transform:uppercase}
h1{font-size:clamp(34px,6vw,78px);line-height:1.04;letter-spacing:-.065em;margin:12px 0 20px;overflow-wrap:anywhere}h2{font-weight:550;letter-spacing:-.8px;font-size:23px}
section{margin-top:42px;border-top:1px solid var(--line);padding-top:6px}
.hero{margin-top:52px;display:grid;grid-template-columns:2fr 1fr;gap:32px;align-items:end}
em{display:block;color:var(--green);font:600 clamp(42px,8vw,95px)/1 system-ui;letter-spacing:-.07em}
.badge{color:var(--green)}.badge:before{content:'●  '}.num{color:var(--orange);margin-right:12px}
.scroll{overflow:auto}table{width:100%;border-collapse:collapse;white-space:nowrap}th,td{text-align:left;padding:14px 15px 14px 0;border-bottom:1px solid #2a2a2a}td{font-size:14px}.good{color:var(--green)}.bad{color:var(--orange)}
.track{background:#242628;height:10px;overflow:hidden;flex:1;min-width:110px}.track i{display:block;height:100%;background:var(--orange)}
.row{margin:14px 0}.row code{width:32%;min-width:180px}.row span{font:13px ui-monospace,monospace;width:80px;text-align:right}
details{border-bottom:1px solid var(--line);padding:16px 0}summary{cursor:pointer}summary:hover,button:hover{color:white}button{background:transparent;color:var(--muted);border:1px solid #444;border-radius:6px;padding:5px 12px;cursor:pointer}
html{scroll-padding-top:18px}nav{display:flex;gap:8px 24px;flex-wrap:wrap;margin-top:18px}
nav a{font-size:14px;color:var(--muted);text-decoration:none;padding:4px 0;border-bottom:1px solid var(--line)}
nav a:hover,nav a:focus-visible{color:var(--text);border-color:var(--orange)}
.hero>div{min-width:0}.hero h1{font-size:clamp(32px,5vw,68px)}.hero em{font-size:clamp(38px,6vw,78px)}
.hero .neutral{color:var(--text)}.hero .tentative,.tentative{color:#f7bd63}.hero .stopped{color:#ff936d}
.hero p{margin:8px 0 0}.hero .command{display:block;color:#ceccc5}
code,td,em{font-variant-numeric:tabular-nums}.verdict{font-weight:550}
.raw{word-spacing:3px;font-size:13px}.raw strong{font-family:system-ui;word-spacing:normal;color:var(--text)}
summary{overflow-wrap:anywhere}.answer{max-width:84ch}.try{color:var(--text)}pre{overflow:auto;background:#1d1e1f;border-radius:6px;padding:12px;font:13px/1.6 ui-monospace,Consolas,monospace}
.result-note{color:var(--text);font-size:15px;margin-top:0}
[hidden]{display:none!important}
#stack{display:flex;flex-direction:column-reverse;gap:2px;min-height:42px}.level{position:relative;height:29px}.frame{position:absolute;height:29px;overflow:hidden;white-space:nowrap;padding:5px 7px;border-radius:3px;text-align:left;background:#e26036;color:#1b100b;border:none}.frame:hover,.frame:focus{filter:brightness(1.2);color:#161616}
footer{margin-top:50px;color:#94918f;font:12px ui-monospace,monospace}p{overflow-wrap:anywhere}

:root{--text:#f3f0e7;--orange:#ff6a2b;--muted:#aaa9a4}
header svg{width:205px;max-width:60vw;height:auto}
.results{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:22px;border-block:1px solid var(--line);margin:28px 0;padding:24px 0}
.results strong{display:block;color:var(--text);font-size:15px;margin-top:8px;font-weight:540;overflow-wrap:anywhere}
article{margin:18px 0;padding:3px 0 3px 16px;border-left:2px solid var(--orange);overflow-wrap:anywhere}
article>code{color:var(--text);font-size:14px}article div{color:var(--muted);font-size:14px}
article p{margin:6px 0;color:var(--text)}article .tested{color:var(--green)}
:focus-visible{outline:2px solid var(--orange);outline-offset:3px}
@media(max-width:850px){.results{grid-template-columns:repeat(2,minmax(0,1fr))}}
@media(max-width:550px){.results{gap:15px;margin:18px 0;padding:16px 0}.results strong{font-size:14px;margin-top:3px}
nav{gap:6px 16px}.hero p{font-size:14px}section{margin-top:30px}
header{gap:8px;padding-bottom:15px}.results small{font-size:10px}}
@media(max-width:320px){.results{grid-template-columns:1fr}}
@media print{nav{display:none}body{background:white;color:black}header svg{background:#121212;padding:10px}p,small,th,code,.results strong,article>code,article p,article div{color:#222}section{break-inside:avoid}button{display:none}.track{print-color-adjust:exact}}

@media(max-width:700px){.hero{grid-template-columns:1fr;margin-top:28px;gap:22px}.hero h1{font-size:clamp(29px,8vw,42px)}.row code{width:100%}header small{font-size:10px}body{padding-top:16px}}
`;
// Only sampled names and durations enter the chart. Always encode '<' before placing JSON in HTML.
const chart = `
const root={name:'All samples',time:0,kids:new Map()};
for(const [frames,t] of JSON.parse(document.getElementById('samples').textContent)){
 let node=root;node.time+=t;
 for(const name of frames){
  if(!node.kids.has(name))node.kids.set(name,{name,time:0,kids:new Map(),parent:node});
  node=node.kids.get(name);node.time+=t;
 }
}
const canvas=document.getElementById('stack'), detail=document.getElementById('detail');
let current=root;
function show(node){detail.textContent=node.name+'    /    '+(node.time*1000).toFixed(2)+' ms    /    '+(100*node.time/root.time).toFixed(1)+'% of displayed samples'}
function draw(n){
 current=n;canvas.replaceChildren();if(!root.time){detail.textContent='No stack samples available';return}
 show(n);
 function frame(node,left,depth){
  const w=node.time*100/n.time;if(w<0.18)return;
  if(!canvas.children[depth]){const layer=document.createElement('div');layer.className='level';canvas.append(layer)}
  const btn=document.createElement('button');btn.className='frame';btn.style.left=left+'%';btn.style.width='calc('+w+'% - 1px)';
  btn.style.background='hsl('+(12+depth*4%28)+' 85% '+(58+depth%4*4)+'%)';
  btn.textContent=node.name;btn.title=node.name;btn.onfocus=btn.onmouseenter=()=>show(node);btn.onmouseleave=()=>show(current);btn.onclick=()=>draw(node);
  canvas.children[depth].append(btn);
  for(const child of [...node.kids.values()].sort((a,b)=>b.time-a.time)){frame(child,left,depth+1);left+=child.time*100/n.time}
 }
 frame(n,0,0)
}
document.getElementById('reset').onclick=()=>draw(root);
document.getElementById('up').onclick=()=>draw(current.parent||root);
draw(root)
`;

const certainty = {
  measured: 'Counted during the run',
  likely: 'Time measured, cause read from the code',
  unknown: 'Time measured, cause not known',
};
const seconds = (s: number) => (s >= 1 ? s.toFixed(2) + ' s' : ms(s));
const spot = (f: Finding) =>
  f.where
    ? f.where.file +
      (f.where.line ? ':' + f.where.line : '') +
      (f.where.function ? ' · ' + f.where.function : '')
    : '';
const paragraphs = (lines: readonly string[], kind = '') =>
  lines.map((line) => `<p${kind ? ` class="${kind}"` : ''}>${esc(line)}</p>`).join('');
const track = (title: string, value: string, ratio: number) =>
  `<div class="row"><code>${esc(title)}</code><div class="track"><i style="width:${Math.max(0, Math.min(100, ratio * 100))}%"></i></div><span>${esc(value)}</span></div>`;

function problem(f: Finding, open: boolean) {
  const code = f.lines?.some((at) => at.code)
    ? '<pre>' +
      f.lines
        .map((at) =>
          esc(pct(at.share).padStart(6) + '  ' + String(at.line).padStart(5) + '  ' + (at.code ?? '')),
        )
        .join('\n') +
      '</pre>'
    : '';
  const places =
    f.places && f.places.length > 1
      ? paragraphs(f.places.map((p) => p.file + ':' + p.line + ' · ' + p.note))
      : '';
  return `<details${open ? ' open' : ''}><summary><span class="num">${f.number}</span>${pct(f.share)} &nbsp;·&nbsp; ${esc(f.title.replaceAll('`', ''))}</summary>
<article><code>${esc(spot(f))}</code><div>${esc(f.label)} · ${seconds(f.seconds)}${f.upTo ? ' · the whole run gets ' + f.upTo.toFixed(2) + '× faster at best' : ''} · ${certainty[f.certainty]}</div>
${code}${places}${paragraphs(f.evidence, 'evidence')}<p class="try">${esc(f.try)}</p><div>${esc(f.keep)}</div></article></details>`;
}

function checked(a: Attempt, open: boolean) {
  const r = a.result;
  const t = r?.timing;
  const v = a.verdict;
  const facts = [
    ...(v ? [v.reason, ...(v.next ? [v.next] : []), ...v.warnings] : r ? [r.reason] : []),
    ...(a.paths?.length ? ['Files: ' + a.paths.join(', ')] : []),
    ...(a.functions?.length ? ['Functions: ' + a.functions.join(', ')] : []),
    ...(r?.replay
      ? [
          replayLabel(r.replay) +
            '. ' +
            r.replay.caught +
            ' of ' +
            r.replay.mutants +
            ' planted errors caught.',
        ]
      : []),
    ...(r?.checks?.length ? ['Also passed: ' + r.checks.join(', ')] : []),
    ...(t?.limits?.checks ?? []).map(limitText),
    ...(t?.recheck ? [recheckLabel(t.recheck, t)] : []),
  ];
  const rows = measuredRows(t);
  const table = rows.length
    ? `<div class="scroll"><table><thead><tr><th>Measurement</th><th>Before</th><th>After</th><th>Difference</th></tr></thead><tbody>${rows.map((row) => `<tr><td>${esc(row.label)}</td><td>${esc(row.before)}</td><td>${esc(row.after)}</td><td>${esc(row.change)}</td></tr>`).join('')}</tbody></table></div>`
    : '';
  return `<details${open ? ' open' : ''}><summary>${esc(a.id)} &nbsp;·&nbsp; ${esc(headline(a))}</summary>${t ? distribution(t, !!v?.ok) : ''}${table}${paragraphs(facts)}</details>`;
}
/** Sessions of 4.5.0 have a result without the two answers. */
export const headline = (a: Attempt) =>
  a.verdict?.headline ??
  (a.result
    ? { keep: 'Faster', rejected: 'Not accepted', inconclusive: 'I cannot tell' }[a.result.status]
    : 'Not checked');

/** One page with everything a session knows, and the same as Markdown. */
export function report(s: Session, dir: string) {
  const { scan } = s;
  const found = findings(scan);
  const last = s.attempts.findLast((a) => a.result);
  const t = last?.verdict?.ok ? last.result?.timing : undefined;
  const top = found.findings[0];
  const warnings = outputWarnings(scan);
  const title = basename(s.root);
  const mark = readFileSync(new URL('../docs/assets/wordmark-gap.svg', import.meta.url), 'utf8').trim();
  const digest = createHash('sha256').update(chart).digest('base64');
  const libraries = usedLibraries(scan);
  const own = scan.hot.filter((h) => h.self > 0).slice(0, 10);
  const [big, small, tone] = last
    ? [
        t
          ? t.speedup.toFixed(2) + '×'
          : { faster: 'Faster', slower: 'Slower', 'not-faster': 'No gain', unknown: 'Unclear' }[
              last.verdict?.speed ?? 'unknown'
            ],
        headline(last),
        last.verdict?.ok
          ? 'badge'
          : last.verdict?.result === 'changed' || last.verdict?.speed === 'slower'
            ? 'stopped'
            : 'tentative',
      ]
    : top
      ? [
          pct(top.share),
          top.label + ' · ' + seconds(top.seconds) + ' of ' + seconds(scan.seconds),
          'neutral',
        ]
      : [seconds(scan.seconds), 'No problem stood out', 'neutral'];
  const facts: [string, string][] = [
    ['Run', seconds(scan.seconds)],
    ['Peak memory', scan.usage?.peakBytes ? quantity(scan.usage.peakBytes, 'bytes') : 'Not measured'],
    ['CPU time', scan.usage?.cpuSeconds ? seconds(scan.usage.cpuSeconds) : 'Not measured'],
    ['Problems', String(found.findings.length + found.smaller)],
  ];
  const sections = [
    [
      'problems',
      'Problems',
      found.findings.map((f) => problem(f, f.number === 1)).join('') || paragraphs([found.summary]),
    ],
    [
      'checks',
      'Checks of your edits',
      s.attempts
        .toReversed()
        .slice(0, 40)
        .map((a, i) => checked(a, i === 0))
        .join(''),
    ],
    [
      'whole',
      'The whole run',
      found.account.map((part) => track(part.title, pct(part.share), part.share)).join('') +
        libraries
          .map((row) =>
            track(row.name + (row.caller ? ', called by ' + row.caller : ''), pct(row.share), row.share),
          )
          .join(''),
    ],
    [
      'flames',
      'Flame graph',
      scan.flame.length
        ? '<div><button id="up">Up</button> <button id="reset">Reset</button></div><p>Click a block to look inside it. Its width is its part of the run.</p><div id="stack"></div><p id="detail"></p>'
        : '',
    ],
    [
      'functions',
      'Functions, own time',
      own.map((h) => track(symbolId(h.symbol), ms(h.self), h.share)).join(''),
    ],
    ['notes', 'About this measurement', paragraphs(found.notes.filter((note) => !warnings.includes(note)))],
  ].filter(([, , body]) => body) as [string, string, string][];
  const doc = `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'sha256-${digest}'; style-src 'unsafe-inline'">
<title>${esc(title)} · Fast Anything</title><style>${style}${distributionStyle}</style>
<header>${mark}<small>${esc(title)} &nbsp; / &nbsp; ${esc(s.created.slice(0, 10))}</small></header>
<div class="hero"><div><small>${last ? 'Last check' : 'Most expensive'}</small><h1>${esc(top?.where?.function ?? top?.where?.file ?? title)}</h1><code class="command">${esc(commandLabel(scan.command))}</code></div>
<div><em class="${tone}">${esc(big)}</em><p>${esc(small)}</p></div></div>
<div class="results">${facts.map(([name, value]) => `<div><small>${esc(name)}</small><strong>${esc(value)}</strong></div>`).join('')}</div>
${warnings.map((w) => '<p><strong>' + esc(w) + '</strong></p>').join('')}
<nav aria-label="Sections">${sections.map(([id, name]) => `<a href="#${id}">${name}</a>`).join('')}</nav>
${sections.map(([id, name, body]) => `<section id="${id}"><h2>${name}</h2>${body}</section>`).join('\n')}
<footer>${esc(s.id)} · Measured on this command and this computer.</footer>
${scan.flame.length ? `<script id="samples" type="application/json">${JSON.stringify(scan.flame).replaceAll('<', '\\u003c')}</script><script>${chart}</script>` : ''}</html>`;
  const path = join(dir, 'report.html');
  atomic(path, doc);
  const md = (text: string) => esc(text).replaceAll('|', '\\|').replaceAll('\n', ' ');
  atomic(
    join(dir, 'report.md'),
    [
      '# ' + md(title) + ' · Fast Anything',
      '',
      '`' +
        clean(commandLabel(scan.command)).replaceAll('`', "'") +
        '` took ' +
        seconds(scan.seconds) +
        '.',
      ...warnings.map((w) => '\n> ' + md(w)),
      '',
      '## Problems',
      '',
      ...(found.findings.length
        ? found.findings.flatMap((f) => [
            f.number +
              '. **' +
              pct(f.share) +
              '** ' +
              md(f.title.replaceAll('`', '')) +
              (f.where ? ' (`' + spot(f) + '`)' : ''),
            '   ' + certainty[f.certainty] + '. ' + md(f.try),
          ])
        : [found.summary]),
      ...(s.attempts.length
        ? [
            '',
            '## Checks',
            '',
            '| Check | Answer | Before | After | Range |',
            '|---|---|---:|---:|---|',
            ...s.attempts.map((a) => {
              const time = a.result?.timing;
              return (
                '| ' +
                [
                  a.id,
                  md(headline(a)),
                  time ? ms(time.before) : '',
                  time ? ms(time.after) : '',
                  time ? time.low.toFixed(2) + '× to ' + time.high.toFixed(2) + '×' : '',
                ].join(' | ') +
                ' |'
              );
            }),
          ]
        : []),
      '',
    ].join('\n'),
  );
  return path;
}
