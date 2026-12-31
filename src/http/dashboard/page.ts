import { FAVICON, TOUCH_ICON } from "./icon.js";
import { LOGIN_CSS, LOGIN_HTML, LOGIN_JS } from "./login-ui.js";

const TEMPLATE = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>switchboard</title>
<meta name="theme-color" content="#0a2e24">
<meta name="color-scheme" content="dark">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-title" content="switchboard">
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">
<meta name="robots" content="noindex,nofollow">
<link rel="apple-touch-icon" href="__TOUCH_ICON__">
<link rel="icon" type="image/png" href="__FAVICON__">
<style>
:root{color-scheme:dark;--mask:#0a2e24;--mask-2:#0d382c;--mask-3:#124536;--chip:#121614;--copper:#bc8526;--copper-hi:#e2b45c;--cyan:#2a9cc8;--ind:#818cf8;
--silk:#eef0e4;--silk-2:#b9cdbf;--silk-3:#7f9c8c;--line:#2b5a49;--good:#7ee08a;--warn:#ffc24a;--bad:#ff6b5e;
--mono:ui-monospace,"SF Mono","JetBrains Mono","Cascadia Mono",Menlo,Consolas,monospace;
--sans:ui-sans-serif,-apple-system,"Segoe UI",Roboto,"Helvetica Neue",sans-serif}
*{box-sizing:border-box;margin:0;padding:0}
html{background:var(--mask);color:var(--silk);-webkit-text-size-adjust:100%}
body{font:15px/1.4 var(--sans);min-height:100vh;
padding:max(14px,env(safe-area-inset-top)) max(12px,env(safe-area-inset-right)) max(40px,env(safe-area-inset-bottom)) max(12px,env(safe-area-inset-left));
background:radial-gradient(circle at 1px 1px,rgba(238,240,228,.05) 1px,transparent 1.4px) 0 0/18px 18px,radial-gradient(1200px 700px at 80% -10%,#10473a 0%,transparent 60%),var(--mask);overflow-x:hidden}
body.locked{overflow:hidden}
a{color:var(--copper-hi);text-underline-offset:3px}
b{font-weight:650}
code,.mono{font-family:var(--mono)}
button{font:inherit;color:inherit}
.traces{position:fixed;inset:0;width:100%;height:100%;z-index:0;pointer-events:none;opacity:.5}
.traces path{fill:none;stroke:#1c5a45;stroke-width:2}
.traces circle{fill:var(--mask);stroke:#2f6e57;stroke-width:2}
.traces .pulse{stroke:var(--copper);stroke-dasharray:6 400;animation:flow 6s linear infinite;opacity:.8}
.traces .pulse.b{stroke:var(--ind);animation-duration:9s;animation-delay:-3s}
@keyframes flow{from{stroke-dashoffset:406}to{stroke-dashoffset:0}}
.board-head,.board,.board-foot{position:relative;z-index:1;max-width:1240px;margin:0 auto}
.board-head{display:grid;grid-template-columns:minmax(0,1fr) auto;gap:10px 16px;align-items:end;padding:6px 4px 14px;border-bottom:2px dashed var(--line);margin-bottom:16px}
.logo{min-width:0}
.silk-small,.refdes,dt,.hero-label,.facts span,.key,.sublab,.summary span,.lab{font-family:var(--mono);text-transform:uppercase;letter-spacing:.09em;font-size:11px;color:var(--silk-3)}
h1{font:800 clamp(30px,9vw,76px)/.9 var(--mono);letter-spacing:-.04em;color:var(--silk);margin-top:6px}
h1 .rev{font-size:clamp(10px,.24em,16px);letter-spacing:.16em;vertical-align:top;margin-left:.7em;padding:2px 5px;border:1.5px solid var(--ind);color:var(--ind);position:relative;top:.5em;white-space:nowrap}
.leds{display:flex;gap:14px;align-self:start;padding-top:4px}
.led-wrap{display:grid;justify-items:center;gap:4px;font:10px var(--mono);color:var(--silk-3);letter-spacing:.1em}
.led{width:12px;height:8px;border-radius:2px;background:#333;display:block}
.led-pwr{background:var(--ind);box-shadow:0 0 10px #818cf8aa}
.led-act{background:#1f4d2a;transition:background .1s,box-shadow .1s}
.led-act.on{background:#57ff6d;box-shadow:0 0 12px #57ff6dcc}
.led-act.dead{background:#ff3b30;box-shadow:0 0 10px #ff3b30aa}
.head-facts{grid-column:1/-1;display:flex;flex-wrap:wrap;gap:6px 22px;min-width:0}
.head-facts div{display:flex;gap:8px;align-items:baseline;min-width:0;max-width:100%}
dd{font:600 15px var(--mono);color:var(--silk);overflow-wrap:anywhere}
.refresh.paused dd,.refresh.paused .dot{color:var(--warn)}
.refresh.offline dd,.refresh.denied dd{color:var(--bad)}
.dot{display:inline-block;width:9px;height:9px;border-radius:50%;background:var(--silk-3);margin-right:7px;vertical-align:0}
.refresh.live .dot{background:var(--good);box-shadow:0 0 8px var(--good)}
.refresh.offline .dot,.refresh.denied .dot{background:var(--bad)}
.refresh.paused .dot{background:var(--warn)}
.banner{position:relative;z-index:1;max-width:1240px;margin:0 auto 14px;padding:10px 12px;border-radius:6px;background:rgba(255,107,94,.1);border:1.5px solid var(--bad);color:#ffc7c1;font-size:14px}
.summary{grid-column:1/-1;list-style:none;display:grid;grid-template-columns:repeat(8,1fr);gap:1.5px;border:1.5px solid var(--line);border-radius:6px;overflow:hidden;background:var(--line)}
.summary span{overflow-wrap:anywhere}
.summary li{padding:8px 11px;background:#0b3228;display:grid;gap:1px;align-content:start;min-width:0}
.summary b{font:650 20px/1.2 var(--mono);color:var(--silk);white-space:nowrap;font-variant-numeric:tabular-nums}
.summary b small{font-size:13px;color:var(--silk-3);font-weight:500}
.summary .k-working b,.summary .k-subs b{color:var(--ind)}
.summary .k-idle b{color:var(--good)}
.summary .k-failed.on b{color:var(--bad)}
.summary .k-waiting.hot{background:#3a3414;box-shadow:inset 0 0 0 1.5px var(--warn)}
.summary .k-waiting.hot b{color:var(--warn);font-size:26px;line-height:1.1}
.summary .k-waiting.hot span{color:var(--warn)}
@media(max-width:820px){.summary{grid-template-columns:repeat(6,1fr)}
.summary li{grid-column:span 2}
.summary .k-total{grid-column:span 4}
.summary.hot .k-total{grid-column:span 2}
.summary.hot .k-waiting{grid-column:span 6;order:-1}}
.board{display:grid;gap:16px;grid-template-columns:repeat(auto-fill,minmax(min(100%,340px),1fr))}
.part{position:relative;background:var(--mask-2);border:1.5px solid var(--line);border-radius:8px;padding:30px 16px 16px;min-width:0;box-shadow:inset 0 1px 0 rgba(255,255,255,.04),0 6px 18px rgba(0,0,0,.25)}
.part::before,.part::after{content:"";position:absolute;top:9px;width:9px;height:9px;border-radius:50%;border:2px solid var(--copper);background:var(--mask)}
.part::before{left:9px}.part::after{right:9px}
.part.wide{grid-column:1/-1}
@media(max-width:480px){.part{padding:30px 12px 14px}.now{gap:6px}.now .big{padding:8px 10px}}
.refdes{position:absolute;top:8px;left:26px;right:26px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;color:var(--silk-2)}
.refdes .count{color:var(--silk-3);margin-left:6px}
.hero{font:750 54px/1 var(--mono);letter-spacing:-.03em;color:var(--silk);font-variant-numeric:tabular-nums}
.hero.md{font-size:42px}
.hero small{font-size:18px;font-weight:600;letter-spacing:0;color:var(--silk-2);margin-left:4px}
.hero-label{margin-top:4px}
.facts{display:grid;grid-template-columns:repeat(3,1fr);gap:10px;margin-top:14px}
.facts div{display:grid;gap:2px;min-width:0}
.facts b{font:650 16px var(--mono);color:var(--silk);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.sublab{display:flex;align-items:center;gap:10px;margin:16px 0 8px;padding-top:12px;border-top:1px dashed var(--line);color:var(--silk-2)}
.sublab .count{color:var(--silk-3)}
.sp{flex:1}
.row{display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0}
.sub{color:var(--silk-3);font-size:12.5px}
.note{color:var(--silk-3);font-size:12.5px;margin:10px 0 0}
.desc{margin:8px 0 0;color:var(--silk-2);font-size:13.5px}
.badge{display:inline-block;border-radius:3px;padding:0 6px;font:600 10.5px/17px var(--mono);letter-spacing:.07em;text-transform:uppercase;border:1px solid var(--line);color:var(--silk-2);white-space:nowrap}
.drv-claude{color:#f0a37a;border-color:rgba(240,163,122,.45)}
.drv-acp{color:#6cc6d9;border-color:rgba(108,198,217,.45)}
.drv-fake{color:var(--silk-3)}
.b-default{color:var(--copper-hi);border-color:var(--copper)}
.b-down{color:#e07a5f;border-color:#e07a5f}
.b-ro{color:var(--good);border-color:rgba(126,224,138,.4)}
.b-destr{color:var(--bad);border-color:rgba(255,107,94,.5)}
.b-req{color:var(--warn);border-color:rgba(255,194,74,.45)}
.b-exp{color:var(--warn);border-color:rgba(255,194,74,.4)}
.b-ind{color:var(--ind);border-color:rgba(129,140,248,.5)}
.pill{display:inline-flex;align-items:center;gap:6px;border-radius:10px;padding:1px 9px 1px 7px;font:600 10.5px/16px var(--mono);letter-spacing:.08em;border:1px solid currentColor;text-transform:uppercase;white-space:nowrap}
.pill::before{content:"";width:6px;height:6px;border-radius:50%;background:currentColor}
.s-running{color:var(--ind)}.s-completed{color:var(--good)}.s-stopped{color:var(--silk-2)}
.s-waiting{color:var(--warn)}.s-working,.s-starting{color:var(--ind)}.s-idle{color:var(--good)}.s-failed{color:var(--bad)}.s-parked{color:var(--silk-2)}.s-closed{color:var(--silk-3)}
.pill.s-working::before,.pill.s-starting::before,.pill.s-running::before{animation:pulse2 1.6s ease-in-out infinite}
@keyframes pulse2{0%,100%{opacity:1}50%{opacity:.35}}
.livedot{width:8px;height:8px;border-radius:50%;background:#3b4a43;flex:none}
.livedot.on{background:var(--good);box-shadow:0 0 8px var(--good)}
.agents{display:grid;gap:16px;grid-template-columns:repeat(auto-fill,minmax(min(100%,380px),1fr))}
.ic{--sp:0px;display:flex;padding:9px 0;min-width:0;background:repeating-linear-gradient(90deg,var(--copper) 0 6px,transparent 6px 14px) top/calc(100% - 32px) 9px no-repeat,repeating-linear-gradient(90deg,var(--copper) 0 6px,transparent 6px 14px) bottom/calc(100% - 32px) 9px no-repeat,repeating-linear-gradient(0deg,var(--copper) 0 6px,transparent 6px 14px) left/var(--sp) calc(100% - 32px) no-repeat,repeating-linear-gradient(0deg,var(--copper) 0 6px,transparent 6px 14px) right/var(--sp) calc(100% - 32px) no-repeat}
@media(min-width:600px){.ic{--sp:9px;padding:9px}}
.ic-body{flex:1;background:linear-gradient(145deg,#1b201d,var(--chip));border-radius:6px;padding:16px 14px 14px;border:1px solid #2a302c;position:relative;min-width:0}
.ic-body::before{content:"";position:absolute;left:8px;top:8px;width:7px;height:7px;border-radius:50%;background:#2a302c}
.ic .refdes2{font:11px var(--mono);text-transform:uppercase;letter-spacing:.09em;color:var(--silk-3);padding-left:10px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.ic-top{display:flex;align-items:flex-start;gap:10px;margin-top:8px;flex-wrap:wrap}
.ic-name{font:800 26px/1.05 var(--mono);letter-spacing:-.02em;overflow-wrap:anywhere;min-width:0;display:flex;flex-wrap:wrap;gap:6px 10px;align-items:center}
.ic-live{margin-left:auto;text-align:right}
.ic-live b{font:750 38px/1 var(--mono);display:block;font-variant-numeric:tabular-nums;color:var(--silk)}
.ic-live.on b{color:var(--ind)}
.ic-live span{font:10.5px var(--mono);text-transform:uppercase;letter-spacing:.09em;color:var(--silk-3)}
.ic-spec{font:12px var(--mono);color:var(--silk-2);margin-top:8px;overflow-wrap:anywhere}
.ic-spec i{font-style:normal;color:var(--silk-3)}
.chips{display:flex;flex-wrap:wrap;gap:6px;margin-top:10px}
.chip{background:rgba(0,0,0,.3);border:1px solid var(--line);border-radius:12px;padding:2px 10px;font:12px var(--mono);cursor:pointer;color:var(--silk)}
.chip.s-waiting{border-color:var(--warn)}.chip.s-working,.chip.s-starting{border-color:var(--ind)}.chip.s-idle{border-color:var(--good)}
.chip .cs{display:inline-block;width:6px;height:6px;border-radius:50%;background:currentColor;margin-right:6px}
.chip:focus-visible,.scard:focus-visible,.tabs button:focus-visible,.tbtn:focus-visible,.x:focus-visible{outline:2px solid var(--ind);outline-offset:2px}
.mdls{margin-top:12px}
.mdl{padding:9px 0;border-top:1px dashed #33403a}
.mdl .mh{display:flex;flex-wrap:wrap;gap:3px 10px;align-items:baseline}
.mdl .ml{font-weight:650;font-size:14px}
.mdl .mi{font:11.5px var(--mono);color:var(--silk-3);overflow-wrap:anywhere}
.mdl .mp{font:11.5px var(--mono);color:var(--copper-hi);margin-left:auto;text-align:right}
.mdl .mp.none{color:var(--silk-3)}
.mdl .md{font-size:12.5px;color:var(--silk-2);margin-top:3px}
.mdl .mn{font-size:12px;color:var(--silk-3);margin-top:2px}
.mdl.def{border-top-color:var(--copper)}
.mdl .mk{flex:0 0 auto;min-height:36px;padding:0 12px;border-radius:8px;border:1px solid var(--copper);background:transparent;color:var(--copper-hi);font:600 12px var(--mono);cursor:pointer;touch-action:manipulation}
.mdl .mk:disabled{opacity:.5;cursor:default}
.mdl .mk:focus-visible,.mreset:focus-visible{outline:2px solid var(--ind);outline-offset:2px}
.mdl .mr{font:11px var(--mono);color:var(--silk-2);margin-top:3px}
.mdl .mr.none{color:var(--silk-3)}
.mdls.flip{display:grid;perspective:1200px;cursor:pointer;-webkit-tap-highlight-color:transparent;border-radius:6px}
.mdls.flip:focus-visible{outline:2px solid var(--ind);outline-offset:4px}
.flip-in{display:grid;grid-area:1/1;transform-style:preserve-3d;transition:transform .45s ease}
.mdls.flipped .flip-in{transform:rotateY(180deg)}
.face{grid-area:1/1;min-width:0;backface-visibility:hidden;-webkit-backface-visibility:hidden;transition:visibility 0s .225s}
.face.back{transform:rotateY(180deg)}
.mdls.flipped .face.front,.mdls:not(.flipped) .face.back{visibility:hidden}
.bc-leg{display:flex;flex-wrap:wrap;gap:4px 14px;font:11px var(--mono);color:var(--silk-2);margin:2px 0 8px}
.bc-leg i{display:inline-block;width:10px;height:5px;border-radius:2px;margin-right:5px;vertical-align:middle}
.bc-row{display:grid;grid-template-columns:minmax(0,36%) minmax(0,1fr);gap:0 10px;align-items:center;padding:7px 0;border-top:1px dashed #33403a}
.bc-name{font-weight:650;font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.bc-bars{display:flex;flex-direction:column;gap:2px;min-width:0}
.bc-line{display:flex;align-items:center;gap:6px;height:8px;font:9px/8px var(--mono);color:var(--silk-2)}
.bc-track{flex:1;min-width:0;display:flex;align-items:center}
.bc-bar{height:4px;border-radius:2px}
.bc-rk{flex:0 0 30px;text-align:right}
.bc-tps{flex:0 0 54px;text-align:right;color:var(--silk-3)}
.bc-line.none{color:var(--silk-3)}
.c-coding{background:#e2b45c}.c-terminal{background:#a594f9}.c-reasoning{background:#56b4e9}.c-intelligence{background:#cc79a7}.c-speed{background:#d55e00}.c-value{background:#3ccf9a}
.bc-note{font-size:11.5px;color:var(--silk-3);margin:8px 0 0}
.bc-note a{color:var(--copper-hi)}
.mreset{margin-top:8px;min-height:36px;padding:0;border:0;background:none;color:var(--copper-hi);font:12px var(--mono);text-decoration:underline;cursor:pointer;text-align:left;touch-action:manipulation}
.mreset:disabled{opacity:.5;cursor:default}
.merr{font:12px var(--mono);color:#ffc7c1;margin-top:6px}
.wsrow{display:flex;flex-wrap:wrap;gap:8px}
.wchip{flex:1 1 230px;min-width:0;display:grid;grid-template-columns:14px 1fr;gap:1px 10px;padding:8px 10px 8px 8px;border-radius:5px;background:rgba(0,0,0,.16);border:1px solid #1d4a3b}
.pin{width:14px;height:14px;border-radius:3px;border:2px solid var(--copper);display:grid;place-items:center;grid-row:span 3;margin-top:2px}
.pin::after{content:"";width:6px;height:6px;border-radius:50%;background:var(--good);box-shadow:0 0 8px var(--good)}
.wchip .wn{font:600 14px var(--mono);display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.wchip .wp{font:11.5px var(--mono);color:var(--silk-3);overflow-wrap:anywhere}
.wchip .wd{font-size:12.5px;color:var(--silk-2)}
.win{margin-top:16px}
.win:first-of-type{margin-top:14px}
.win .wh{display:flex;align-items:baseline;gap:4px 12px;flex-wrap:wrap}
.win .pctn{font:750 40px/1 var(--mono);letter-spacing:-.03em;font-variant-numeric:tabular-nums}
.win .pctn small{font-size:16px;color:var(--silk-2)}
.gs{font:700 11px var(--mono);text-transform:uppercase;letter-spacing:.09em}
.gs.allowed{color:var(--good)}.gs.warning{color:var(--warn)}.gs.rejected{color:var(--bad)}
.segs{display:flex;gap:2px;height:22px;margin-top:8px;border-radius:4px;overflow:hidden;background:var(--mask)}
.segs i{flex:1;background:var(--mask-3);display:block}
.segs i.on{background:var(--copper)}
.segs.warning i.on{background:var(--warn)}
.segs.rejected i.on{background:var(--bad)}
.segs.allowed i.on:last-of-type{border-right:2px solid #ffd98a}
.wmeta{display:flex;justify-content:space-between;gap:10px;margin-top:5px;font:11px var(--mono);color:var(--silk-3);flex-wrap:wrap}
.bars{display:flex;align-items:flex-end;gap:6px;height:116px;margin-top:14px;padding-bottom:0;border-bottom:1px solid var(--line)}
.bar{flex:1;display:flex;flex-direction:column;align-items:center;justify-content:flex-end;height:100%;min-width:0}
.bar i{display:block;width:100%;background:linear-gradient(0deg,var(--copper),var(--copper-hi));border-top:2px solid #ffd98a;border-radius:2px 2px 0 0;min-height:2px}
.bar i.z{background:var(--mask-3);border-top:0}
.bar b{font:600 11px var(--mono);margin-bottom:3px;color:var(--silk-2)}
.barlab{display:flex;gap:6px;margin-top:4px}
.barlab span{flex:1;text-align:center;font:10px var(--mono);color:var(--silk-3)}
.row-line{display:flex;justify-content:space-between;gap:10px;align-items:baseline;margin-top:12px;padding-top:10px;border-top:1px dashed var(--line)}
.row-line b{font:600 14px var(--mono);text-align:right}
table.plain{width:100%;border-collapse:collapse;font-size:13px}
table.plain th{text-align:left;font:500 10.5px var(--mono);color:var(--silk-3);text-transform:uppercase;letter-spacing:.08em;padding:0 6px 6px}
table.plain td{padding:7px 6px;border-top:1px solid var(--line);overflow-wrap:anywhere;vertical-align:top;font-family:var(--mono)}
table.plain td b{color:var(--silk)}
.searchbar{display:flex;gap:8px;margin:8px 0}
.searchbar input{flex:1;min-width:0;font:13px var(--mono);color:var(--silk);background:rgba(0,0,0,.28);border:1px solid var(--line);border-radius:6px;padding:7px 10px}
tr.pick{cursor:pointer}
tr.pick:hover td{background:rgba(255,255,255,.03)}
.empty{color:var(--silk-3);font-size:13px;padding:14px;border:1px dashed var(--line);border-radius:6px;text-align:center}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(100%,300px),1fr));gap:8px}
.gh2{display:flex;align-items:center;gap:10px;margin:22px 0 8px;font:600 12px var(--mono);text-transform:uppercase;letter-spacing:.09em}
.gh2:first-child{margin-top:2px}
.gh2 .count{border:1px solid currentColor;border-radius:10px;padding:0 8px;font-size:11px}
.sgroups{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,300px),1fr));gap:0 14px;align-items:start}
.board-group.g-waiting{grid-column:1/-1}
.sgroups>details,.sgroups>.inactive,.sgroups>.more{grid-column:1/-1}
.sgroups.inactive{margin:0}
.more{justify-self:stretch;margin:12px 0 4px;padding:10px 14px;min-height:44px;background:rgba(0,0,0,.2);border:1px solid var(--line);border-radius:6px;color:var(--silk-2);font:600 12px var(--mono);text-transform:uppercase;letter-spacing:.09em;cursor:pointer}
.more:hover{background:rgba(0,0,0,.3);color:var(--silk)}
.more:focus-visible{outline:2px solid var(--ind);outline-offset:2px}
.board-group.g-waiting .gh2{color:var(--warn)}
.board-group.g-waiting .gh2::before{content:"";width:8px;height:8px;border-radius:50%;background:var(--warn);box-shadow:0 0 10px var(--warn)}
.scard{background:rgba(0,0,0,.2);border-left:3px solid var(--line);border-radius:4px;padding:10px 12px;min-width:0;cursor:pointer;display:block;width:100%;text-align:left;overflow-wrap:anywhere}
.scard:hover{background:rgba(0,0,0,.3)}
.scard.st-waiting{border-left-color:var(--warn);background:rgba(255,194,74,.06)}
.scard.st-working,.scard.st-starting{border-left-color:var(--ind)}
.scard.st-idle{border-left-color:var(--good)}
.scard.st-failed{border-left-color:var(--bad)}
.scard .name{font:650 15px var(--mono)}
.b-subs{color:var(--ind);border-color:rgba(129,140,248,.5)}
.stree{flex:1 1 100%;display:grid;justify-items:start;gap:5px;margin:8px 0 2px 6px;padding-left:16px}
.sbr{position:relative;min-width:0}
.sbr::before{content:"";position:absolute;left:-16px;top:-5px;bottom:-5px;border-left:1px solid rgba(129,140,248,.55)}
.sbr:first-child::before{top:-8px}
.sbr:last-child::before{bottom:50%}
.sbr::after{content:"";position:absolute;left:-16px;top:50%;width:12px;border-top:1px solid rgba(129,140,248,.55)}
.sbox{width:fit-content;min-width:200px;max-width:min(100%,520px);background:rgba(129,140,248,.07);border:1px solid rgba(129,140,248,.3);border-left:2px solid var(--ind);border-radius:3px;padding:4px 8px}
.sbox .sb-d{font:600 12.5px var(--sans);color:var(--silk);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.sbox .sb-m{font:11px var(--mono);color:var(--silk-3);display:flex;flex-wrap:wrap;gap:0 10px}
.smore{font:11px var(--mono);color:var(--silk-3);padding:2px 0}
.b-queued{color:var(--warn);border-color:rgba(255,194,74,.5)}
.queue{margin:0;padding:0;list-style:none;display:grid;gap:6px}
.q-row{background:rgba(0,0,0,.2);border-left:3px solid var(--warn);border-radius:4px;padding:8px 10px;display:grid;gap:3px;overflow-wrap:anywhere;white-space:pre-wrap}
.q-row .qm{font:11.5px var(--mono);color:var(--silk-3)}
.drainnote{margin-top:12px;padding:8px 12px;border:1.5px solid var(--warn);border-radius:6px;background:rgba(255,194,74,.08);font-size:14px}
.now{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:10px}
.now .big{background:rgba(0,0,0,.22);border:1.5px solid var(--line);border-radius:6px;padding:10px 14px;display:grid;gap:2px;min-width:0}
.now .big b{font:800 clamp(30px,8vw,46px)/1 var(--mono);font-variant-numeric:tabular-nums;color:var(--silk-3)}
.now .big span{font:11px var(--mono);text-transform:uppercase;letter-spacing:.09em;color:var(--silk-3)}
.now .big.on{border-color:var(--ind)}.now .big.on b{color:var(--ind)}
.now .big.hot{border-color:var(--warn);background:rgba(255,194,74,.08)}.now .big.hot b{color:var(--warn)}
.nowlist{display:grid;gap:6px;margin-top:12px}
.nrow{display:flex;flex-wrap:wrap;align-items:center;gap:4px 10px;background:rgba(0,0,0,.2);border-left:3px solid var(--ind);border-radius:4px;padding:8px 12px;cursor:pointer;min-width:0;overflow-wrap:anywhere}
.nrow:hover{background:rgba(0,0,0,.3)}
.nrow.st-waiting{border-left-color:var(--warn)}
.nrow .name{font:650 15px var(--mono)}
.nrow .sub{flex:1 1 100%;font:13px var(--sans);color:var(--silk-2)}
.nrow .act{flex:1 1 100%;margin:0}
.nrow:focus-visible{outline:2px solid var(--ind);outline-offset:2px}
.subs{margin:0;padding:0;list-style:none;display:grid;gap:6px}
.sub-row{background:rgba(0,0,0,.2);border-left:3px solid var(--line);border-radius:4px;padding:8px 10px;display:grid;gap:3px;overflow-wrap:anywhere}
.sub-row.run{border-left-color:var(--ind)}.sub-row.completed{border-left-color:var(--good)}.sub-row.failed{border-left-color:var(--bad)}
.sub-row .sd{font-weight:600}
.sub-row .sm{font:11.5px var(--mono);color:var(--silk-3);display:flex;flex-wrap:wrap;gap:2px 12px}
.age{color:var(--silk-3);font:11.5px var(--mono);font-variant-numeric:tabular-nums}
.title{margin:6px 0 2px;font-weight:600}
.act{font:12px var(--mono);color:var(--silk-3);margin-top:6px;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden}
div.pending{margin-top:8px;border:1px solid rgba(255,194,74,.55);background:rgba(255,194,74,.08);border-radius:5px;padding:8px 10px}
.pending-h{color:var(--warn);font:700 10.5px var(--mono);text-transform:uppercase;letter-spacing:.09em}
.pending-q{margin-top:3px;white-space:pre-wrap}
.scard .pending-q{display:-webkit-box;-webkit-line-clamp:3;-webkit-box-orient:vertical;overflow:hidden}
.opts{display:flex;flex-wrap:wrap;gap:6px;margin-top:6px}
.opt{border:1px solid rgba(255,194,74,.5);border-radius:10px;padding:0 9px;font:11.5px var(--mono);color:#ffd58a}
.optlist{margin:6px 0 0;padding:0;list-style:none}
.optlist li{padding:5px 0;border-top:1px solid rgba(255,194,74,.2)}
.optlist li small{display:block;color:var(--silk-3)}
.answers{display:flex;flex-direction:column;gap:8px;margin-top:10px}
.answers button{min-height:44px;padding:10px 14px;border-radius:8px;border:1.5px solid rgba(255,194,74,.6);background:rgba(255,194,74,.12);color:#ffd58a;font:600 15px var(--mono);text-align:left;cursor:pointer;touch-action:manipulation;-webkit-tap-highlight-color:rgba(255,194,74,.3)}
.answers button.k-reject_once,.answers button.k-reject_always{border-color:rgba(255,107,94,.7);background:rgba(255,107,94,.1);color:#ffc7c1}
.answers button:disabled{opacity:.5;cursor:default}
.answers button.armed{background:rgba(255,194,74,.35);color:#fff}
.answers button.armed.k-reject_once,.answers button.armed.k-reject_always{background:rgba(255,107,94,.35)}
.answers .ans-msg{font:12px var(--mono);color:var(--silk-3)}
.answers .ans-msg.err{color:#ffc7c1}
.answers .ans-msg:empty{display:none}
.answers .ans-row{display:flex;gap:8px}
.answers .ans-text{flex:1;min-width:0;min-height:44px;padding:10px 12px;border-radius:8px;border:1.5px solid rgba(255,194,74,.6);background:rgba(0,0,0,.25);color:inherit;font:16px var(--mono)}
.answers .ans-send{flex:none}
.jump,.kbtn{cursor:pointer;touch-action:manipulation;font:inherit;color:inherit;text-align:left}
.now button.big{width:100%}
.summary .kbtn{all:unset;display:grid;gap:1px;align-content:start;margin:-8px -11px;padding:8px 11px;cursor:pointer;touch-action:manipulation}
details.closed>summary,details.fold>summary{cursor:pointer;color:var(--silk-2);margin:16px 0 8px;font:600 12px var(--mono);text-transform:uppercase;letter-spacing:.09em}
details.fold>summary{margin:12px 0 6px}
.tabs{display:flex;gap:6px;flex-wrap:wrap}
.tabs button{font:600 11px var(--mono);letter-spacing:.08em;text-transform:uppercase;color:var(--silk-2);background:transparent;border:1px solid var(--line);border-radius:12px;padding:6px 13px;cursor:pointer}
.tabs button[aria-selected=true]{background:var(--copper);border-color:var(--copper);color:#1a1203}
.tbtn{font:600 11px var(--mono);letter-spacing:.08em;text-transform:uppercase;background:transparent;border:1px solid var(--line);border-radius:12px;padding:5px 12px;cursor:pointer;color:var(--silk-2)}
.tbtn[aria-pressed=true]{background:var(--ind);border-color:var(--ind);color:#0d1033}
.kv{display:grid;grid-template-columns:max-content 1fr;gap:6px 16px;margin:0}
.kv dd{font:13px var(--mono);overflow-wrap:anywhere;font-weight:500}
pre{margin:0;white-space:pre-wrap;overflow-wrap:anywhere;font-family:var(--mono);font-size:12.5px}
pre.box{background:rgba(0,0,0,.28);border:1px solid var(--line);border-radius:6px;padding:12px;max-height:60vh;overflow:auto;color:var(--silk-2)}
.tool{border-top:1px dashed var(--line);padding:14px 0}
.tool-h{display:flex;flex-wrap:wrap;gap:6px 8px;align-items:baseline}
.tool-h .name{font:700 15px var(--mono);color:var(--copper-hi)}
.tool-h .tt{color:var(--silk-3)}
table.schema{width:100%;border-collapse:collapse;margin-top:10px;font-size:13px}
table.schema th{text-align:left;font:500 10.5px var(--mono);color:var(--silk-3);text-transform:uppercase;letter-spacing:.08em;padding:4px 8px;border-bottom:1px solid var(--line)}
table.schema td{padding:6px 8px;vertical-align:top;border-bottom:1px solid var(--line);overflow-wrap:anywhere}
table.schema td.p{font:600 13px var(--mono)}
.cons{display:flex;flex-wrap:wrap;gap:4px}
.cons span{font:11.5px var(--mono);background:rgba(0,0,0,.3);border-radius:3px;padding:0 6px}
@media(max-width:719px){
table.schema thead,table.plain.stack thead{display:none}
table.schema,table.schema tbody,table.schema tr,table.schema td,table.plain.stack,table.plain.stack tbody,table.plain.stack tr,table.plain.stack td{display:block;width:100%}
table.schema tr,table.plain.stack tr{padding:8px 0;border-bottom:1px solid var(--line)}
table.schema td,table.plain.stack td{border:0;padding:2px 0}
table.schema td[data-l]::before,table.plain.stack td[data-l]::before{content:attr(data-l) " ";color:var(--silk-3);font-size:10px;text-transform:uppercase;letter-spacing:.08em;margin-right:6px}
table.schema td.p::before{content:none}}
a.ext{color:var(--copper-hi)}
.board-foot{margin-top:22px;text-align:center;font:11px var(--mono);color:var(--silk-3);letter-spacing:.05em}
#scrim{position:fixed;inset:0;background:rgba(2,14,10,.65);z-index:20;opacity:0;pointer-events:none;transition:opacity .2s}
#scrim.open{opacity:1;pointer-events:auto}
#drawer{position:fixed;z-index:21;background:var(--mask-2);border:1.5px solid var(--line);display:flex;flex-direction:column;transition:transform .22s ease;left:0;right:0;bottom:0;height:90vh;height:90dvh;border-radius:14px 14px 0 0;transform:translateY(105%);padding-bottom:env(safe-area-inset-bottom);box-shadow:0 -10px 40px rgba(0,0,0,.5)}
#drawer.open{transform:none}
@media(min-width:900px){#drawer{left:auto;top:0;height:100vh;width:min(580px,100vw);border-radius:0;transform:translateX(105%);padding-right:env(safe-area-inset-right)}}
.dh{display:flex;align-items:center;gap:10px;padding:14px 16px;border-bottom:2px dashed var(--line);padding-top:max(14px,env(safe-area-inset-top))}
.dh .name{font:800 20px var(--mono);letter-spacing:-.02em;overflow-wrap:anywhere;min-width:0}
.dh .x{background:transparent;border:1.5px solid var(--copper);border-radius:50%;width:36px;height:36px;cursor:pointer;font-size:1.1rem;line-height:1;color:var(--copper-hi);flex:none}
.db{overflow-y:auto;overflow-x:hidden;padding:12px 16px 24px;flex:1;overscroll-behavior:contain;-webkit-overflow-scrolling:touch}
.dtitle{font-size:17px;font-weight:600;margin:2px 0 12px}
.tl{margin:12px 0 0;padding:0 0 0 14px;border-left:2px solid var(--line);list-style:none}
.ev{position:relative;margin:0 0 10px;padding:0 0 0 4px;min-width:0}
.ev::before{content:"";position:absolute;left:-20px;top:7px;width:8px;height:8px;border-radius:50%;background:var(--line)}
.ev .eh{display:flex;gap:8px;align-items:baseline;font:11px var(--mono);color:var(--silk-3)}
.ev .eh .k{color:var(--silk-2);text-transform:uppercase;letter-spacing:.08em}
.ev .eb{margin-top:2px;white-space:pre-wrap;overflow-wrap:anywhere}
.ev.e-prompt::before{background:var(--ind)}
.ev.e-prompt .eb{background:rgba(129,140,248,.12);border:1px solid rgba(129,140,248,.4);border-radius:6px;padding:8px 10px}
.ev.e-text::before{background:var(--silk-2)}
.ev.e-tool .eb{font:12.5px var(--mono)}
.ev.e-tool.t-done::before{background:var(--good)}.ev.e-tool.t-failed::before{background:var(--bad)}.ev.e-tool.t-running::before{background:var(--ind)}
.ev.e-request::before{background:var(--warn)}
.ev.e-error::before{background:var(--bad)}.ev.e-error .eb{color:#ffc7c1}
.ev.e-turn_end::before{background:var(--copper)}
.ev.e-note .eb,.ev.e-session .eb{color:var(--silk-3);font-style:italic}
.more{background:none;border:0;color:var(--copper-hi);cursor:pointer;padding:2px 0;font:12px var(--mono)}
.plan{margin:2px 0 0;padding:0;list-style:none;font-size:13.5px}
.plan li::before{content:"○ ";color:var(--silk-3)}.plan li.completed::before{content:"● ";color:var(--good)}.plan li.in_progress::before{content:"◐ ";color:var(--ind)}
@media(max-width:480px){h1 .rev{display:block;width:fit-content;margin:8px 0 0;top:0}.hero{font-size:46px}.ic-name{font-size:23px}}
@media(prefers-reduced-motion:reduce){*,*::before,*::after{animation:none!important;transition:none!important;scroll-behavior:auto!important}}
__LOGIN_CSS__
</style>
</head>
<body>
<svg class="traces" aria-hidden="true" viewBox="0 0 1440 900" preserveAspectRatio="xMidYMid slice">
<path d="M-20 150H230L270 190H560L600 150H940L980 110H1460"/><circle cx="230" cy="150" r="5"/><circle cx="940" cy="150" r="5"/>
<path d="M-20 420H120L170 470H430L470 430H700L740 470H1100L1140 430H1460"/><circle cx="430" cy="470" r="5"/><circle cx="1100" cy="470" r="5"/>
<path d="M-20 700H300L340 660H780L820 700H1200L1240 740H1460"/><circle cx="300" cy="700" r="5"/><circle cx="1200" cy="700" r="5"/>
<path d="M360 -20V120L400 160V520L360 560V920"/><circle cx="400" cy="340" r="5"/>
<path d="M1020 -20V240L1060 280V620L1020 660V920"/><circle cx="1060" cy="450" r="5"/>
<path class="pulse" d="M-20 150H230L270 190H560L600 150H940L980 110H1460"/>
<path class="pulse b" d="M-20 700H300L340 660H780L820 700H1200L1240 740H1460"/>
</svg>
<header class="board-head">
<div class="logo">
<div class="silk-small">MCP control plane · agent sessions</div>
<h1>SWITCHBOARD<span class="rev" id="ver">v</span></h1>
</div>
<div class="leds">
<div class="led-wrap"><i class="led led-pwr"></i><span>PWR</span></div>
<div class="led-wrap"><i class="led led-act" id="led"></i><span>ACT</span></div>
</div>
<dl class="head-facts">
<div><dt>uptime</dt><dd id="uptime">–</dd></div>
<div><dt>auth</dt><dd id="auth">–</dd></div>
<div class="refresh" id="refresh"><dt>feed</dt><dd><i class="dot"></i><span id="refreshText">connecting</span></dd></div>
</dl>
<ul class="summary" id="kpis" aria-label="Summary"></ul>
</header>
<div id="banner" class="banner" hidden></div>
__LOGIN_HTML__
<main class="board" id="main"><div class="empty" style="grid-column:1/-1">Loading…</div></main>
<section class="board" style="margin-top:16px">
<div class="part wide">
<div class="refdes">J4 · tools &amp; connections</div>
<nav class="tabs" id="tabs" role="tablist" aria-label="Sections"></nav>
<div id="tabbody"></div>
</div>
</section>
<footer class="board-foot">switchboard · polling every 3 s · paused while hidden</footer>
<div id="scrim"></div>
<aside id="drawer" role="dialog" aria-modal="true" aria-label="Session detail">
<div class="dh" id="dhead"></div>
<div class="db" id="dbody">
<div id="dmeta"></div>
<div id="dpending"></div>
<div id="dsubs"></div>
<div id="dqueue"></div>
<div class="sublab">Timeline</div>
<div class="note" id="dnote"></div>
<ol class="tl" id="timeline"></ol>
</div>
</aside>
<script>
(function () {
  "use strict";
  var POLL_MS = 3000;
  var INACTIVE_KEY = "switchboard.inactiveOpen";
  var INACTIVE_LIMIT = 5;
  var LIVE_GROUPS = ["waiting", "working"];
  var CLOSED_NOTE = "Showing the 100 most recent closed sessions.";
  var GROUPS = [
    { id: "waiting", label: "Waiting on you", states: ["waiting"] },
    { id: "working", label: "Working", states: ["working", "starting"] },
    { id: "idle", label: "Idle", states: ["idle"] },
    { id: "parked", label: "Parked", states: ["parked"] },
    { id: "failed", label: "Failed", states: ["failed"] },
    { id: "closed", label: "Closed", states: ["closed"] }
  ];
  var TABS = [["tools", "Tools"], ["connections", "Connections"]];
  function tabList() { return state && state.archive ? TABS.concat([["archive", "Archive"]]) : TABS; }
  var archUi = { q: "", results: null, viewing: null, summary: null, error: null };

  var state = null;
  var mcp = null;
  var mcpError = null;
  var skew = 0;
  var tab = "tools";
  var rawTools = false;
  var closedOpen = false;
  var inactiveOpen = readInactiveOpen();
  var costOpen = false;
  var lastKey = "";
  var timer = null;
  var busy = false;
  var drawer = { name: null, lastSeq: 0, seen: {}, tools: {}, loaded: false, truncated: false, missing: false };

  function $(id) { return document.getElementById(id); }

  function h(tag, attrs) {
    var el = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v === null || v === undefined || v === false) return;
        if (k === "class") el.className = v;
        else if (k === "text") el.textContent = v;
        else if (k.slice(0, 2) === "on") el.addEventListener(k.slice(2), v);
        else el.setAttribute(k, v === true ? "" : String(v));
      });
    }
    for (var i = 2; i < arguments.length; i++) add(el, arguments[i]);
    return el;
  }
  function add(el, c) {
    if (c === null || c === undefined || c === false) return;
    if (Array.isArray(c)) c.forEach(function (x) { add(el, x); });
    else if (typeof c === "string" || typeof c === "number") el.appendChild(document.createTextNode(String(c)));
    else el.appendChild(c);
  }
  function clear(el) { while (el.firstChild) el.removeChild(el.firstChild); return el; }

  function nowMs() { return Date.now() + skew; }
  function dur(ms) {
    var s = Math.max(0, Math.round(ms / 1000));
    if (s < 60) return s + "s";
    var m = Math.floor(s / 60);
    if (m < 60) return m + "m";
    var hh = Math.floor(m / 60);
    if (hh < 48) return hh + "h" + (m % 60 ? " " + (m % 60) + "m" : "");
    return Math.floor(hh / 24) + "d " + (hh % 24) + "h";
  }
  function ago(iso) { return dur(nowMs() - Date.parse(iso)) + " ago"; }
  function until(iso) {
    var d = Date.parse(iso) - nowMs();
    return d <= 0 ? "expired" : "in " + dur(d);
  }
  function clock(iso) { return new Date(iso).toLocaleTimeString([], { hour12: false }); }
  function fullTime(iso) { return new Date(iso).toLocaleString(); }
  function hostOf(id) {
    try { return new URL(id).host; } catch (e) { return id; }
  }
  function plural(n, w) { return n + " " + w + (n === 1 ? "" : "s"); }

  function driverOf(agentId) {
    var a = state && state.agents.filter(function (x) { return x.id === agentId; })[0];
    return a ? a.driver : "";
  }
  function agentBadge(id) {
    var d = driverOf(id);
    return h("span", { class: "badge drv-" + d, title: d ? "driver: " + d : "" }, id);
  }
  function pill(st, down) { return h("span", { class: "pill s-" + st, title: down ? "its machine is not answering; last known state" : null }, down ? st + " · unreachable" : st); }

  function postJson(url, body) {
    return fetch(url, {
      method: "POST", cache: "no-store", credentials: "same-origin",
      headers: { accept: "application/json", "content-type": "application/json" },
      body: JSON.stringify(body)
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (j) {
        if (!res.ok) {
          var e = new Error(j.message || "HTTP " + res.status);
          e.status = res.status;
          throw e;
        }
        return j;
      });
    });
  }

  var answerState = {};

  function answerUi(session, p) {
    var st = answerState[p.id] || (answerState[p.id] = {});
    var choices = answerChoices(p);
    var msg = h("div", { class: "ans-msg" + (st.err ? " err" : "") });
    var buttons = [];
    var input = null;
    var sendText = null;
    function controls() { return buttons.concat(sendText ? [sendText] : []); }
    function paint() {
      var armed = st.armed !== undefined && Date.now() < st.until ? st.armed : undefined;
      buttons.forEach(function (b, i) {
        var on = armed === i;
        b.textContent = on ? "Tap again to confirm: " + choices[i].label : choices[i].label;
        b.classList.toggle("armed", on);
      });
      controls().forEach(function (b) { b.disabled = !!(st.sending || st.sent); });
      if (input) input.disabled = !!(st.sending || st.sent);
      msg.className = "ans-msg" + (st.err ? " err" : "");
      msg.textContent = st.sending ? "Sending…" : st.sent ? "Sent: " + st.sent : st.err ? "Not sent: " + st.err : "";
    }
    function send(answer, label) {
      st.armed = undefined;
      st.sending = true;
      st.err = null;
      paint();
      postJson("/dashboard/api/sessions/" + encodeURIComponent(session) + "/respond", { request: p.id, answer: answer })
        .then(function () {
          st.sending = false;
          st.sent = label;
          paint();
          if (drawer.name === session) { drawer.pendingKey = null; fetchDetail().catch(function () {}); }
          lastKey = "";
          tick();
        }, function (err) {
          st.sending = false;
          st.err = err.message;
          paint();
        });
    }
    if (choices) {
      buttons = choices.map(function (c, i) {
        return h("button", {
          type: "button", class: "ans-btn" + (c.kind ? " k-" + c.kind : ""),
          onclick: function () {
            if (st.sending || st.sent) return;
            if (st.armed !== i || Date.now() >= st.until) {
              st.armed = i;
              st.until = Date.now() + 6000;
              paint();
              setTimeout(paint, 6050);
              return;
            }
            send(c.answer, c.label);
          }
        }, c.label);
      });
    }
    if (p.kind === "question") {
      input = h("input", {
        type: "text", class: "ans-text", "aria-label": "Type an answer",
        placeholder: p.questions.length > 1 ? "Type answers, separated by ;" : "Type an answer",
        oninput: function (e) { st.draft = e.target.value; },
        onkeydown: function (e) { if (e.key === "Enter") { e.preventDefault(); sendText.click(); } }
      });
      input.value = st.draft || "";
      sendText = h("button", {
        type: "button", class: "ans-btn ans-send",
        onclick: function () {
          var t = (input.value || "").trim();
          if (!t || st.sending || st.sent) return;
          send(t, t);
        }
      }, "Send answer");
    }
    paint();
    return h("div", {
      class: "answers", "data-answers": p.id,
      onclick: function (e) { e.stopPropagation(); },
      onkeydown: function (e) { e.stopPropagation(); }
    }, buttons, input ? h("div", { class: "ans-row" }, input, sendText) : null, msg);
  }

  function answerChoices(p) {
    if (p.kind === "approval") {
      return p.options.map(function (o) { return { label: o.label, answer: o.id, kind: o.kind }; });
    }
    var q = p.questions[0];
    if (p.questions.length !== 1 || q.multiSelect || !q.options.length) return null;
    return q.options.map(function (o) { return { label: o.label, answer: o.label }; });
  }

  function syncTimelineAnswers() {
    var cur = drawer.detail && drawer.detail.state === "waiting" ? drawer.detail.pending : null;
    Array.prototype.forEach.call($("timeline").querySelectorAll("[data-req]"), function (el) {
      var live = cur && el.getAttribute("data-req") === cur.id;
      var existing = el.querySelector(".answers");
      if (!live) { if (existing) existing.remove(); return; }
      if (existing) return;
      var box = el.querySelector(".pending");
      if (box) box.insertBefore(answerUi(drawer.name, cur), box.querySelector("details.fold"));
    });
  }

  function pendingBlock(p, compact, session) {
    var box = h("div", { class: "pending", "data-req-id": p.id });
    if (p.kind === "approval") {
      box.appendChild(h("div", { class: "pending-h" }, "Approval needed · ", h("code", null, p.tool)));
      box.appendChild(h("div", { class: "pending-q", text: p.summary }));
      if (!compact) {
        box.appendChild(h("ul", { class: "optlist" }, p.options.map(function (o) {
          return h("li", null, o.label, h("small", null, o.kind + " · id " + o.id));
        })));
      }
      if (session) box.appendChild(answerUi(session, p));
      if (!compact && p.input !== undefined) {
        box.appendChild(h("details", { class: "fold" }, h("summary", null, "tool input"), h("pre", { class: "box", text: JSON.stringify(p.input, null, 2) })));
      }
      return box;
    }
    var qs = compact ? p.questions.slice(0, 1) : p.questions;
    box.appendChild(h("div", { class: "pending-h" }, "Question" + (p.questions.length > 1 ? "s" : "") + " for you"));
    qs.forEach(function (q) {
      box.appendChild(h("div", { class: "pending-q" }, q.header ? h("b", null, q.header + " — ") : null, q.question));
      if (q.multiSelect) box.appendChild(h("div", { class: "sub" }, "more than one allowed"));
      if (!compact || !answerChoices(p)) {
        box.appendChild(h("ul", { class: "optlist" }, q.options.map(function (o, i) {
          return h("li", null, (i + 1) + ". " + o.label, o.description ? h("small", null, o.description) : null);
        })));
      }
    });
    if (compact && p.questions.length > 1) box.appendChild(h("div", { class: "sub" }, "+" + (p.questions.length - 1) + " more; open the session to read them all"));
    if (session) box.appendChild(answerUi(session, p));
    return box;
  }

  function jumpToWaiting() {
    var g = document.querySelector(".board-group.g-waiting");
    if (g) g.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  function sessionByName(name) {
    return state && state.sessions.filter(function (s) { return s.name === name; })[0];
  }

  function part(ref, cls, children) {
    var el = h("section", { class: "part " + (cls || "") }, h("div", { class: "refdes" }, ref));
    add(el, children);
    return el;
  }
  function sublab(text, count) {
    return h("div", { class: "sublab" }, text, count !== undefined ? h("span", { class: "count" }, count) : null);
  }
  function openSession(n) { location.hash = "#session/" + encodeURIComponent(n); }

  function subsBadge(s) {
    var n = s.subagents ? s.subagents.running : 0;
    return n > 0 ? h("span", { class: "badge b-subs", title: "subagents running now" }, plural(n, "subagent") + " running") : null;
  }

  function subTree(s) {
    var list = s.runningSubagents || [];
    if (!list.length) return null;
    var more = (s.subagents ? s.subagents.running : 0) - list.length;
    var items = list.map(function (a) {
      var meta = [a.agentType, a.model].filter(Boolean).join(" · ");
      return h("div", { class: "sbr" },
        h("div", { class: "sbox", title: (a.description || "subagent") + " · started " + fullTime(a.startedAt) },
          h("div", { class: "sb-d" }, a.description || "subagent"),
          h("div", { class: "sb-m" },
            meta ? h("span", null, meta) : null,
            h("span", null, "running " + dur(Math.max(0, nowMs() - Date.parse(a.startedAt)))))));
    });
    if (more > 0) items.push(h("div", { class: "sbr" }, h("div", { class: "smore" }, "+" + more + " more")));
    return h("div", { class: "stree", role: "list", "aria-label": "running subagents" }, items);
  }

  function queuedBadge(s) {
    return s.queued > 0 ? h("span", { class: "badge b-queued", title: "messages waiting for the next turn" }, s.queued + " queued") : null;
  }

  function isExecuting(s) {
    return s.state === "working" || s.state === "starting" || (s.subagents && s.subagents.running > 0 && s.state !== "closed");
  }

  function nowRow(s) {
    var last = s.activity.length ? s.activity[s.activity.length - 1] : s.lastActivity;
    return h("div", {
      class: "nrow st-" + s.state, role: "button", tabindex: "0",
      "aria-label": "Open session " + s.name,
      onclick: function () { openSession(s.name); },
      onkeydown: function (e) {
        if (e.key === "Enter" || e.key === " ") { e.preventDefault(); openSession(s.name); }
      }
    },
      h("span", { class: "livedot" + (s.live ? " on" : "") }),
      h("span", { class: "name" }, s.name),
      agentBadge(s.agent),
      pill(s.state, s.unreachable),
      subsBadge(s),
      queuedBadge(s),
      h("span", { class: "sp" }),
      h("span", { class: "age", title: "updated " + fullTime(s.updatedAt) }, dur(nowMs() - Date.parse(s.updatedAt))),
      h("div", { class: "sub" }, s.title),
      last ? h("div", { class: "act" }, last) : null,
      subTree(s),
      s.state === "waiting" && s.pending ? pendingBlock(s.pending, true, s.name) : null);
  }

  function waitingCounter(cls, waiting, children) {
    if (!(waiting > 0)) return h("div", { class: cls }, children);
    return h("button", {
      type: "button", class: cls + " jump", "aria-label": "Show the sessions waiting on you",
      onclick: jumpToWaiting
    }, children);
  }

  function renderNow(root) {
    var c = state.counts;
    var waiting = c.byState.waiting;
    var busy = state.sessions.filter(function (s) { return isExecuting(s) || s.state === "waiting"; })
      .sort(function (a, b) {
        var wa = a.state === "waiting" ? 0 : 1, wb = b.state === "waiting" ? 0 : 1;
        if (wa !== wb) return wa - wb;
        var d = (b.subagents ? b.subagents.running : 0) - (a.subagents ? a.subagents.running : 0);
        return d !== 0 ? d : Date.parse(b.updatedAt) - Date.parse(a.updatedAt);
      });
    var kids = [h("div", { class: "now" },
      h("div", { class: "big" + (c.executing > 0 ? " on" : "") }, h("b", null, c.executing), h("span", null, c.executing === 1 ? "session working now" : "sessions working now")),
      h("div", { class: "big" + (c.subagentsRunning > 0 ? " on" : "") }, h("b", null, c.subagentsRunning), h("span", null, c.subagentsRunning === 1 ? "subagent running" : "subagents running")),
      waitingCounter("big" + (waiting > 0 ? " hot" : ""), waiting, [h("b", null, waiting), h("span", null, "waiting on you")]))];
    kids.push(busy.length
      ? h("div", { class: "nowlist" }, busy.map(nowRow))
      : h("div", { class: "empty", style: "margin-top:12px" }, "Nothing is executing right now."));
    if (state.draining) kids.unshift(h("div", { class: "drainnote" }, "switchboard is restarting: running turns are finishing, new messages are queued and new sessions are refused until it is back."));
    root.appendChild(part("LIVE · executing now", "wide", kids));
  }

  function sessionCard(s) {
    var last = s.activity.length ? s.activity[s.activity.length - 1] : s.lastActivity;
    return h("div", {
      class: "scard st-" + s.state, role: "button", tabindex: "0",
      "aria-label": "Open session " + s.name,
      onclick: function () { openSession(s.name); },
      onkeydown: function (e) {
        if (e.key === "Enter" || e.key === " ") { e.preventDefault(); openSession(s.name); }
      }
    },
      h("div", { class: "row" },
        h("span", { class: "livedot" + (s.live ? " on" : ""), title: s.live ? "process running" : "no process" }),
        h("span", { class: "name" }, s.name),
        agentBadge(s.agent),
        pill(s.state, s.unreachable),
        subsBadge(s),
        queuedBadge(s),
        h("span", { class: "sp" }),
        h("span", { class: "age", title: "updated " + fullTime(s.updatedAt) }, dur(nowMs() - Date.parse(s.updatedAt)))),
      h("div", { class: "title" }, s.title),
      h("div", { class: "sub mono" }, s.workspace + (s.model ? " · " + s.model : "") + (s.owner ? " · " + s.owner : "")),
      last ? h("div", { class: "act" }, last) : null,
      subTree(s),
      s.state === "waiting" && s.pending ? pendingBlock(s.pending, true, s.name) : null);
  }

  function renderHeader() {
    $("ver").textContent = "v" + state.version;
    $("uptime").textContent = dur(state.uptimeSeconds * 1000);
    $("auth").textContent = state.config.auth.login + (state.viewer.email ? " · " + state.viewer.email : "");
  }

  function kpi(cls, n, label, extra, onclick) {
    var body = [h("span", null, label), h("b", null, n, extra || null)];
    if (!onclick) return h("li", { class: cls }, body);
    return h("li", { class: cls }, h("button", { type: "button", class: "kbtn", "aria-label": n + " " + label + ": show them", onclick: onclick }, body));
  }

  function renderKpis() {
    var c = state.counts, b = c.byState;
    var waiting = b.waiting;
    var kp = $("kpis");
    kp.className = "summary" + (waiting > 0 ? " hot" : "");
    clear(kp);
    add(kp, [
      kpi("k-live", c.live, "live agents", h("small", null, " / " + c.maxLive)),
      kpi("k-working", c.executing, "working"),
      kpi("k-subs", c.subagentsRunning, "subagents"),
      kpi("k-waiting" + (waiting > 0 ? " hot" : ""), waiting, "waiting on you", null, waiting > 0 ? jumpToWaiting : null),
      kpi("k-idle", b.idle, "idle"),
      kpi("k-parked", b.parked, "parked"),
      kpi("k-failed" + (b.failed > 0 ? " on" : ""), b.failed, "failed"),
      kpi("k-total", c.total, "total sessions")
    ]);
    document.title = (waiting > 0 ? "(" + waiting + ") " : "") + "switchboard";
  }

  function priceText(m) {
    if (m.inputPrice === undefined && m.outputPrice === undefined) return "no published price";
    var f = function (n) { return n === undefined ? "?" : "$" + (n >= 0.01 ? n.toFixed(2) : String(Number(n.toFixed(4)))); };
    return f(m.inputPrice) + " in / " + f(m.outputPrice) + " out per M tokens";
  }

  var modelUi = {};
  var flipped = {};

  var TAG_AXES = [
    { key: "coding", tag: "webdev" },
    { key: "terminal", tag: "terminal" },
    { key: "reasoning", tag: "reasoning" },
    { key: "intelligence", tag: "intel" },
    { key: "speed", tag: "speed" }
  ];

  function boardAxes() {
    var seen = {};
    ((state.benchmarks && state.benchmarks.boards) || []).forEach(function (b) {
      (b.axes || [b.axis]).forEach(function (x) { seen[x] = true; });
    });
    return seen;
  }

  function rankText(m) {
    var r = m.ranks || {};
    var present = boardAxes();
    if (!TAG_AXES.some(function (a) { return r[a.key]; })) return "";
    var parts = [];
    TAG_AXES.forEach(function (a) {
      if (r[a.key]) parts.push("#" + r[a.key] + " " + a.tag);
      else if (present[a.key]) parts.push(a.tag + ": no data");
    });
    if (r.value) parts.push("#" + r.value + " value");
    return parts.join(" · ");
  }

  function terminalText(t) {
    return t.accuracy.toFixed(1) + "% (" + t.agent + (t.effort ? ", " + t.effort : "") + ")";
  }

  function rankTitle(m) {
    var b = m.bench || {};
    var parts = [];
    if (b.coding) parts.push("Coding, LMArena WebDev " + Math.round(b.coding.rating) + " (" + b.coding.arenaName + ")");
    if (b.terminal) parts.push("Coding, Terminal-Bench " + terminalText(b.terminal));
    if (b.intelligence) parts.push("Intelligence Index " + b.intelligence.score + " (" + b.intelligence.name + ")");
    if (b.speed) parts.push(b.speed.tokensPerSecond.toFixed(0) + " tok/s");
    return parts.join(" · ");
  }

  function setDefaultModel(agentId, model) {
    modelUi[agentId] = { busy: model === null ? "reset" : model };
    lastKey = "";
    render();
    postJson("/dashboard/api/agents/" + encodeURIComponent(agentId) + "/default-model", { model: model })
      .then(function () {
        delete modelUi[agentId];
        lastKey = "";
        return fetchState();
      }, function (err) {
        modelUi[agentId] = { err: err.message };
        lastKey = "";
        render();
      });
  }

  function modelRow(m, a) {
    var none = m.inputPrice === undefined && m.outputPrice === undefined;
    var ui = modelUi[a.id] || {};
    var canEdit = state.viewer && !state.viewer.restricted;
    var title = m.priceSource === "config" ? "price from config" : m.priceSource ? "price from " + m.priceSource + (m.pricedAt ? ", fetched " + fullTime(m.pricedAt) : "") : "";
    return h("div", { class: "mdl" + (m.default ? " def" : "") },
      h("div", { class: "mh" },
        m.label ? h("span", { class: "ml" }, m.label) : null,
        h("code", { class: "mi" }, m.id),
        m.default ? h("span", { class: "badge b-default" }, "★ default") : null,
        h("span", { class: "mp" + (none ? " none" : ""), title: title }, priceText(m)),
        canEdit && !m.default ? h("button", {
          class: "mk", type: "button", disabled: !!ui.busy,
          "aria-label": "Make " + m.id + " the default model for " + a.id,
          onclick: function (e) { e.stopPropagation(); setDefaultModel(a.id, m.id); }
        }, ui.busy === m.id ? "Saving…" : "Make default") : null),
      state.benchmarks ? h("div", { class: "mr" + (rankText(m) ? "" : " none"), title: rankTitle(m) }, rankText(m) || "no benchmark data") : null,
      m.description ? h("div", { class: "md" }, m.description) : null,
      m.notes ? h("div", { class: "mn" }, m.notes) : null);
  }

  var AXES = [
    { key: "coding", name: "WebDev", score: function (m) { return m.bench && m.bench.coding ? m.bench.coding.rating : undefined; } },
    { key: "terminal", name: "Terminal", score: function (m) { return m.bench && m.bench.terminal ? m.bench.terminal.accuracy : undefined; } },
    { key: "reasoning", name: "Reasoning", score: function (m) { return m.bench && m.bench.reasoning ? m.bench.reasoning.rating : undefined; } },
    { key: "intelligence", name: "Intelligence", score: function (m) { return m.bench && m.bench.intelligence ? m.bench.intelligence.score : undefined; } },
    { key: "speed", name: "Speed", score: function (m) { return m.bench && m.bench.speed ? m.bench.speed.tokensPerSecond : undefined; } },
    { key: "value", name: "Value", score: function (m) { return m.valueScore; } }
  ];
  var LEADERBOARD = "https://lmarena.ai/leaderboard";
  var AA_SITE = "https://artificialanalysis.ai";

  function axisPct(models, axis) {
    var vals = models.map(axis.score).filter(function (v) { return v !== undefined; });
    var lo = Math.min.apply(null, vals), hi = Math.max.apply(null, vals);
    return function (m) {
      var v = axis.score(m);
      if (v === undefined) return null;
      return hi === lo ? 100 : 12 + 88 * (v - lo) / (hi - lo);
    };
  }

  function chartRow(m, pcts, axes) {
    return h("div", { class: "bc-row" },
      h("div", { class: "bc-name", title: m.id }, m.label || m.id),
      h("div", { class: "bc-bars" }, axes.map(function (axis) {
        var pct = pcts[axis.key](m);
        var rank = m.ranks && m.ranks[axis.key];
        if (pct === null) return h("div", { class: "bc-line none" }, "no data");
        var tps = axis.key === "speed" ? Math.round(m.bench.speed.tokensPerSecond) + " tok/s"
          : axis.key === "terminal" ? Math.round(m.bench.terminal.accuracy) + "%" : "";
        var tip = axis.key === "terminal" ? terminalText(m.bench.terminal) : tps;
        return h("div", { class: "bc-line", title: axis.name + (rank ? " #" + rank : "") + (tip ? " · " + tip : "") },
          h("div", { class: "bc-track" }, h("div", { class: "bc-bar c-" + axis.key, style: "width:" + pct.toFixed(1) + "%" })),
          tps ? h("span", { class: "bc-tps" }, tps) : null,
          h("span", { class: "bc-rk" }, rank ? "#" + rank : ""));
      })));
  }

  function benchChart(models) {
    var boards = state.benchmarks.boards;
    if (!boards.length) return h("p", { class: "note", style: "margin:4px 0 0" }, "Benchmark data not loaded yet.");
    var has = function (axis) { return boards.some(function (b) { return b.axes.indexOf(axis) >= 0; }); };
    var axes = AXES.filter(function (axis) { return axis.key === "value" ? has("coding") || has("reasoning") : has(axis.key); });
    var pcts = {};
    axes.forEach(function (axis) { pcts[axis.key] = axisPct(models, axis); });
    var asOf = function (axis) {
      var b = boards.filter(function (x) { return (x.axes || [x.axis]).indexOf(axis) >= 0; })[0];
      return b && b.published ? " (" + b.published + ")" : "";
    };
    var link = function (href, text) {
      return h("a", { href: href, target: "_blank", rel: "noopener", onclick: function (e) { e.stopPropagation(); } }, text);
    };
    var sources = [];
    var addSource = function (parts) { if (sources.length) sources.push(" · "); sources.push(parts); };
    if (has("coding")) addSource(["WebDev coding: ", link(LEADERBOARD, "LMArena"), " WebDev" + asOf("coding")]);
    var tb = boards.filter(function (b) { return b.axes.indexOf("terminal") >= 0; })[0];
    if (tb) addSource(["Terminal coding: ", link(tb.url, tb.label), asOf("terminal") + ", best agent run of the exact model"]);
    if (has("reasoning")) addSource(["Reasoning: ", link(LEADERBOARD, "LMArena"), " Text, Hard Prompts" + asOf("reasoning")]);
    if (has("intelligence")) addSource(["Intelligence & speed: ", link(AA_SITE, "Artificial Analysis"), asOf("intelligence")]);
    var fetched = boards.map(function (b) { return b.fetchedAt; }).sort().pop();
    return [
      h("div", { class: "bc-leg" }, axes.map(function (axis) { return h("span", null, h("i", { class: "c-" + axis.key }), axis.name); })),
      models.map(function (m) { return chartRow(m, pcts, axes); }),
      h("p", { class: "bc-note" },
        sources,
        (sources.length ? ". " : "") + "Value: rating above 1000 per blended $ (3:1 in:out). Ranks are within this list. Fetched " + fullTime(fetched) + ".")
    ];
  }

  function toggleFlip(a, el) {
    flipped[a.id] = !flipped[a.id];
    el.classList.toggle("flipped", flipped[a.id]);
    el.setAttribute("aria-pressed", flipped[a.id] ? "true" : "false");
    lastKey = renderKey();
  }

  function modelList(a, models) {
    var ui = modelUi[a.id] || {};
    var configModel = a.configDefault ? models.filter(function (m) { return m.id === a.configDefault; })[0] : null;
    var canEdit = state.viewer && !state.viewer.restricted;
    var front = [
      h("div", { class: "lab", style: "margin-bottom:4px" }, "models · " + models.length + (state.benchmarks ? " · tap to compare" : "")),
      models.map(function (m) { return modelRow(m, a); }),
      canEdit && a.defaultOverridden ? h("button", {
        class: "mreset", type: "button", disabled: !!ui.busy,
        onclick: function (e) { e.stopPropagation(); setDefaultModel(a.id, null); }
      }, ui.busy === "reset" ? "Resetting…" : "Reset to config default (" + ((configModel && configModel.label) || a.configDefault || "none") + ")") : null,
      ui.err ? h("div", { class: "merr", role: "alert" }, "Not changed: " + ui.err) : null
    ];
    if (!state.benchmarks) return h("div", { class: "mdls" }, front);
    var on = !!flipped[a.id];
    var el = h("div", {
      class: "mdls flip" + (on ? " flipped" : ""), role: "button", tabindex: "0", "aria-pressed": on ? "true" : "false",
      onclick: function () { toggleFlip(a, el); },
      onkeydown: function (e) {
        if (e.target !== el || (e.key !== "Enter" && e.key !== " ")) return;
        e.preventDefault();
        toggleFlip(a, el);
      }
    },
      h("div", { class: "flip-in" },
        h("div", { class: "face front" }, front),
        h("div", { class: "face back" },
          h("div", { class: "lab", style: "margin-bottom:4px" }, "models · " + models.length + " · tap to flip back"),
          benchChart(models))));
    return el;
  }

  function agentChip(a, i) {
    var models = state.catalog[a.id] || [];
    var chips = a.liveSessions.map(function (n) {
      var s = sessionByName(n);
      return h("button", {
        class: "chip s-" + (s ? s.state : "idle"), type: "button",
        onclick: function () { openSession(n); }
      }, h("span", { class: "cs" }), n);
    });
    return h("article", { class: "ic" },
      h("div", { class: "ic-body" },
        h("div", { class: "refdes2" }, "U" + (i + 1) + " · " + a.driver + " · " + a.id),
        h("div", { class: "ic-top" },
          h("div", { class: "ic-name" }, a.id, a.default ? h("span", { class: "badge b-default" }, "default") : null, a.unreachable ? h("span", { class: "badge b-down" }, "unreachable") : null),
          h("div", { class: "ic-live" + (a.live > 0 ? " on" : "") }, h("b", null, a.live), h("span", null, a.live === 1 ? "live session" : "live sessions"))),
        h("div", { class: "ic-spec" }, h("i", null, "driver "), a.driver, h("i", null, " · "), a.model || "model: agent default",
          a.runAs ? [h("i", null, " · run_as "), a.runAs] : null,
          a.host ? [h("i", null, " · host "), a.host] : null),
        a.description ? h("p", { class: "desc" }, a.description) : null,
        chips.length ? h("div", { class: "chips" }, chips) : null,
        models.length ? modelList(a, models) : null));
  }

  function renderAgents(root) {
    var kids = [h("div", { class: "agents" }, state.agents.map(agentChip))];
    if (!Object.keys(state.catalog).length) {
      kids.push(h("p", { class: "note" }, "No model catalogs configured. Add [[agents.<id>.models]] entries to choose models per agent."));
    } else {
      var fetched = [];
      Object.keys(state.catalog).forEach(function (id) {
        state.catalog[id].forEach(function (m) { if (m.pricedAt) fetched.push(m.pricedAt); });
      });
      fetched.sort();
      kids.push(h("p", { class: "note" }, "Prices are list prices per million tokens from the providers' pricing pages, for comparison only" +
        (fetched.length ? " (latest fetch " + fullTime(fetched[fetched.length - 1]) + ")." : ".")));
    }
    kids.push(sublab("Workspaces", state.workspaces.length));
    kids.push(h("div", { class: "wsrow" }, state.workspaces.map(function (w) {
      return h("div", { class: "wchip" }, h("i", { class: "pin" }),
        h("div", { class: "wn" }, w.id, w.default ? h("span", { class: "badge b-default" }, "default") : null, w.unreachable ? h("span", { class: "badge b-down" }, "unreachable") : null),
        h("div", { class: "wp" }, (w.host ? w.host + ":" : "") + w.path),
        w.description ? h("div", { class: "wd" }, w.description) : null);
    })));
    root.appendChild(part("J1 · available agents", "wide", kids));
    root.lastChild.firstChild.appendChild(h("span", { class: "count" }, state.agents.length + " ready"));
  }

  function groupOf(s) {
    if (s.state === "idle" && isExecuting(s)) return "working";
    for (var i = 0; i < GROUPS.length; i++) if (GROUPS[i].states.indexOf(s.state) >= 0) return GROUPS[i].id;
    return "idle";
  }

  function readInactiveOpen() {
    try { return localStorage.getItem(INACTIVE_KEY) === "1"; } catch (e) { return false; }
  }

  function writeInactiveOpen(v) {
    try { localStorage.setItem(INACTIVE_KEY, v ? "1" : "0"); } catch (e) {}
  }

  function toggleInactive() {
    inactiveOpen = !inactiveOpen;
    writeInactiveOpen(inactiveOpen);
    var y = window.scrollY;
    lastKey = "";
    render();
    window.scrollTo(0, y);
  }

  function renderSessions(root) {
    var sessions = state.sessions.slice().sort(function (a, b) {
      var d = (b.subagents ? b.subagents.running : 0) - (a.subagents ? a.subagents.running : 0);
      return d !== 0 ? d : Date.parse(b.updatedAt) - Date.parse(a.updatedAt);
    });
    var total = state.counts.byState;
    var inactive = sessions.filter(function (s) { return LIVE_GROUPS.indexOf(groupOf(s)) < 0; })
      .sort(function (a, b) { return Date.parse(b.updatedAt) - Date.parse(a.updatedAt); });
    var collapsed = inactive.length > INACTIVE_LIMIT && !inactiveOpen;
    var shown = {};
    inactive.slice(0, INACTIVE_LIMIT).forEach(function (s) { shown[s.name] = true; });
    var live = [];
    var rest = [];
    GROUPS.forEach(function (g) {
      var all = sessions.filter(function (s) { return groupOf(s) === g.id; });
      if (!all.length) return;
      var isLive = LIVE_GROUPS.indexOf(g.id) >= 0;
      var list = collapsed && !isLive ? all.filter(function (s) { return shown[s.name]; }) : all;
      if (!list.length) return;
      var count = g.id === "closed" ? total.closed : all.length;
      var grid = h("div", { class: "grid" }, list.map(sessionCard));
      var node;
      if (g.id === "closed" && !collapsed) {
        node = h("details", { class: "closed", ontoggle: function (e) { closedOpen = e.target.open; } },
          h("summary", null, "Closed (" + count + ")"), grid);
        if (closedOpen) node.open = true;
        if (count > list.length) node.appendChild(h("p", { class: "note" }, CLOSED_NOTE));
      } else {
        node = h("div", { class: "board-group g-" + g.id },
          h("div", { class: "gh2 s-" + g.states[0] }, g.label, h("span", { class: "count" }, count)), grid);
      }
      (isLive ? live : rest).push(node);
    });
    var kids = live.slice();
    if (rest.length) {
      kids.push(h("div", { class: "sgroups inactive", id: "inactive-groups" }, rest));
      if (inactive.length > INACTIVE_LIMIT) {
        kids.push(h("button", {
          type: "button", class: "more", id: "inactive-toggle",
          "aria-expanded": inactiveOpen ? "true" : "false", "aria-controls": "inactive-groups",
          onclick: toggleInactive
        }, inactiveOpen ? "Show less" : "Show " + (inactive.length - INACTIVE_LIMIT) + " more"));
      }
    }
    if (!kids.length) kids.push(h("div", { class: "empty" }, "No sessions yet. They appear here when a client calls start."));
    var p = part("J3 · session board", "wide", kids.length && !kids[0].classList.contains("empty") ? h("div", { class: "sgroups" }, kids) : kids);
    p.firstChild.appendChild(h("span", { class: "count" }, plural(state.counts.total, "session")));
    root.appendChild(p);
  }

  function typeOf(s) {
    if (!s || typeof s !== "object") return "any";
    if (s.enum) return "enum";
    if (s.const !== undefined) return "const";
    if (Array.isArray(s.type)) return s.type.join(" | ");
    if (s.type === "array") return "array<" + typeOf(s.items) + ">";
    var alt = s.anyOf || s.oneOf;
    if (alt) return alt.map(typeOf).join(" | ");
    return s.type || "any";
  }
  function constraintsOf(s) {
    var c = [];
    if (!s || typeof s !== "object") return c;
    if (s.enum) s.enum.forEach(function (v) { c.push(String(v)); });
    if (s.const !== undefined) c.push("= " + JSON.stringify(s.const));
    if (s.minimum !== undefined) c.push("min " + s.minimum);
    if (s.exclusiveMinimum !== undefined) c.push("> " + s.exclusiveMinimum);
    if (s.maximum !== undefined) c.push("max " + s.maximum);
    if (s.exclusiveMaximum !== undefined) c.push("< " + s.exclusiveMaximum);
    if (s.minLength !== undefined) c.push("minLength " + s.minLength);
    if (s.maxLength !== undefined) c.push("maxLength " + s.maxLength);
    if (s.minItems !== undefined) c.push("minItems " + s.minItems);
    if (s.maxItems !== undefined) c.push("maxItems " + s.maxItems);
    if (s.pattern) c.push("pattern " + s.pattern);
    if (s.format) c.push("format " + s.format);
    if (s.default !== undefined) c.push("default " + JSON.stringify(s.default));
    return c;
  }

  function schemaTable(schema) {
    var props = schema && schema.properties ? Object.keys(schema.properties) : [];
    if (!props.length) return h("p", { class: "sub" }, "No parameters.");
    var required = (schema && schema.required) || [];
    var body = h("tbody");
    props.forEach(function (name) {
      var p = schema.properties[name];
      var req = required.indexOf(name) >= 0;
      body.appendChild(h("tr", null,
        h("td", { class: "p" }, name),
        h("td", { "data-l": "type", class: "mono" }, typeOf(p)),
        h("td", { "data-l": "required" }, h("span", { class: "badge " + (req ? "b-req" : "") }, req ? "required" : "optional")),
        h("td", { "data-l": "constraints" }, h("div", { class: "cons" }, constraintsOf(p).map(function (x) { return h("span", null, x); }))),
        h("td", { "data-l": "about" }, p.description || "")));
    });
    return h("table", { class: "schema" },
      h("thead", null, h("tr", null, ["Param", "Type", "Required", "Constraints", "Description"].map(function (x) { return h("th", null, x); }))), body);
  }

  function money(n) {
    if (!n) return "$0";
    return "$" + (n >= 100 ? n.toFixed(0) : n >= 1 ? n.toFixed(2) : n.toFixed(3));
  }
  function compact(n) {
    if (n >= 1e6) return (n / 1e6).toFixed(1) + "M";
    if (n >= 1e3) return (n / 1e3).toFixed(1) + "k";
    return String(n);
  }
  function pct(u) { return Math.round(u * 100) + "%"; }
  function tokenLine(t) {
    return t.input || t.output ? compact(t.input) + " in / " + compact(t.output) + " out" : "";
  }
  function totalsCell(label, t) {
    var tokens = tokenLine(t);
    return h("td", { "data-l": label },
      t.costUsd > 0 ? h("b", null, money(t.costUsd)) : (t.turns > 0 || tokens ? "—" : "·"),
      tokens ? h("div", { class: "sub mono" }, tokens) : null);
  }

  function segGauge(u, status, label) {
    var n = 24, on = u === undefined ? 0 : Math.max(u > 0 ? 1 : 0, Math.round(Math.min(1, u) * n));
    var cells = [];
    for (var i = 0; i < n; i++) cells.push(h("i", { class: i < on ? "on" : "" }));
    return h("div", { class: "segs " + status, role: "img", "aria-label": label + " " + (u === undefined ? "unknown" : pct(u)) }, cells);
  }

  function gauge(w) {
    var u = w.utilization;
    return h("div", { class: "win" },
      h("div", { class: "lab" }, w.label),
      h("div", { class: "wh" },
        h("span", { class: "pctn" }, u === undefined ? "—" : String(Math.round(u * 100)), u === undefined ? null : h("small", null, "%")),
        h("span", { class: "gs " + w.status }, w.status),
        h("span", { class: "sp" }),
        w.resetsAt ? h("span", { class: "sub mono", title: fullTime(w.resetsAt) }, "resets " + until(w.resetsAt)) : null),
      segGauge(u, w.status, w.label));
  }

  function renderClaudePlan(root, c) {
    var exp = c.source === "probe" || c.probe;
    var kids = [h("div", { class: "row" },
      c.subscriptionType ? h("span", { class: "badge drv-claude" }, c.subscriptionType) : h("span", { class: "sub" }, "plan type unknown"),
      exp ? h("span", { class: "badge b-exp", title: "uses an experimental SDK call" }, "experimental") : null)];
    if (c.windows.length) c.windows.forEach(function (w) { kids.push(gauge(w)); });
    else {
      kids.push(h("p", { class: "desc" }, c.unavailable
        ? "Plan limits do not apply to this account (API key or third-party provider)."
        : "No plan data yet. It appears once a Claude session reports its limits" +
          (c.probe ? ", or when the experimental probe next runs." : "; set [usage.claude] probe = true to fetch it on demand (experimental).")));
    }
    if (c.lastSeenAt) {
      kids.push(h("div", { class: "row-line" }, h("span", { class: "lab" }, "source"),
        h("b", { title: fullTime(c.lastSeenAt) }, (c.source === "probe" ? "probe (experimental)" : "live session") + " · " + ago(c.lastSeenAt))));
    }
    root.appendChild(part("U2 · claude · plan windows", "", kids));
  }

  function renderCost(root, u) {
    var sum = function (k) { return u.agents.reduce(function (n, a) { return n + a[k].costUsd; }, 0); };
    var hasClaude = u.agents.some(function (a) { return a.driver === "claude"; });
    var head = function (cols) { return h("thead", null, h("tr", null, cols.map(function (x) { return h("th", null, x); }))); };
    var body = h("tbody");
    u.agents.forEach(function (a) {
      body.appendChild(h("tr", null,
        h("td", { "data-l": "agent" }, agentBadge(a.agent)),
        totalsCell("today", a.today), totalsCell("7 days", a.week), totalsCell("all time", a.total)));
    });
    var kids = [
      h("div", { class: "hero" }, money(sum("today"))),
      h("div", { class: "hero-label" }, "today · all agents"),
      h("div", { class: "facts", style: "grid-template-columns:1fr 1fr" },
        h("div", null, h("b", null, money(sum("week"))), h("span", null, "7 days")),
        h("div", null, h("b", null, money(sum("total"))), h("span", null, "all time"))),
      hasClaude ? h("p", { class: "note" }, "API-equivalent cost (subscription usage, not a bill). Other agents show the cost they report, if any.") : null,
      h("div", { style: "margin-top:12px" }, h("table", { class: "plain stack" }, head(["Agent", "Today", "7 days", "All time"]), body))
    ];
    root.appendChild(part("U3 · cost · api-equivalent", "", kids));
    if (!u.sessions.length) return;
    var sb = h("tbody");
    u.sessions.forEach(function (s) {
      sb.appendChild(h("tr", null,
        h("td", { "data-l": "session" },
          h("a", { class: "ext", href: "#session/" + encodeURIComponent(s.name) }, s.name),
          h("div", { class: "sub" }, s.title)),
        h("td", { "data-l": "agent" }, agentBadge(s.agent)),
        totalsCell("today", s.today), totalsCell("7 days", s.week), totalsCell("all time", s.total)));
    });
    var det = h("details", { class: "fold", ontoggle: function (e) { costOpen = e.target.open; } },
      h("summary", null, "Cost by session (" + u.sessions.length + ")"),
      h("table", { class: "plain stack" }, head(["Session", "Agent", "Today", "7 days", "All time"]), sb));
    if (costOpen) det.open = true;
    root.lastChild.appendChild(det);
  }

  function renderOllama(root, o) {
    var kids = [
      h("div", { class: "row" },
        o.plan ? h("span", { class: "badge drv-acp" }, o.plan) : h("span", { class: "sub" }, "plan unknown"),
        h("span", { class: "badge b-exp", title: "ollama.com/api/me and /api/usage are undocumented and may change" }, "undocumented API")),
      o.totalRequests !== undefined
        ? [h("div", { class: "hero", style: "margin-top:12px" }, String(o.totalRequests), h("small", null, "req")), h("div", { class: "hero-label" }, "requests · last 7 days (UTC)")]
        : null];
    if (o.days.length) {
      var max = Math.max.apply(null, o.days.map(function (d) { return d.requests; }).concat([1]));
      kids.push(h("div", { class: "bars" }, o.days.map(function (d) {
        return h("div", { class: "bar", title: d.date + " (UTC): " + d.requests + " requests" },
          h("b", null, d.requests), h("i", { class: d.requests ? "" : "z", style: "height:" + Math.max(2, Math.round(d.requests / max * 74)) + "px" }));
      })));
      kids.push(h("div", { class: "barlab" }, o.days.map(function (d) { return h("span", null, d.date.slice(5)); })));
    }
    kids.push(h("div", { class: "row-line" }, h("span", { class: "lab" }, "status"),
      o.fetchedAt ? h("b", { title: fullTime(o.fetchedAt) }, "fetched " + ago(o.fetchedAt)) : h("b", null, "not fetched yet")));
    if (o.error) kids.push(h("p", { class: "note" }, "Could not refresh: " + o.error));
    kids.push(h("p", { class: "note" }, "Quota percentage is not available via the API. ",
      h("a", { class: "ext", href: "https://ollama.com/settings", target: "_blank", rel: "noopener noreferrer" }, "Open ollama.com/settings")));
    root.appendChild(part("U4 · ollama · requests", "", kids));
  }

  function renderUsage(root) {
    var u = state.usage;
    if (u.claude) renderClaudePlan(root, u.claude);
    renderCost(root, u);
    if (u.ollama) renderOllama(root, u.ollama);
  }

  function renderTools(root) {
    if (!mcp) {
      root.appendChild(h("div", { class: "empty", style: "margin-top:12px" }, mcpError ? "Could not read the tool contract: " + mcpError : "Loading the tool contract…"));
      return;
    }
    root.appendChild(h("div", { class: "row", style: "margin-top:14px" },
      h("span", { class: "sub" }, plural(mcp.tools.length, "tool") + " exactly as an MCP client lists them"),
      h("span", { class: "sp" }),
      h("button", {
        class: "tbtn", type: "button", "aria-pressed": rawTools ? "true" : "false",
        onclick: function () { rawTools = !rawTools; lastKey = ""; render(); }
      }, "Raw JSON")));
    root.appendChild(sublab("Server instructions", mcp.instructions.length + " chars"));
    root.appendChild(h("pre", { class: "box", text: mcp.instructions }));
    root.appendChild(sublab("Tools", mcp.tools.length));
    mcp.tools.forEach(function (t) {
      var a = t.annotations || {};
      var head = h("div", { class: "tool-h" },
        h("span", { class: "name" }, t.name),
        t.title ? h("span", { class: "tt" }, t.title) : null,
        a.readOnlyHint ? h("span", { class: "badge b-ro" }, "read-only") : null,
        a.destructiveHint ? h("span", { class: "badge b-destr" }, "destructive") : null,
        a.idempotentHint ? h("span", { class: "badge" }, "idempotent") : null,
        a.openWorldHint ? h("span", { class: "badge" }, "open-world") : null);
      var body = rawTools
        ? h("pre", { class: "box", style: "margin-top:10px", text: JSON.stringify(t, null, 2) })
        : h("div", null, t.description ? h("p", { class: "desc", style: "color:var(--silk)" }, t.description) : null,
          h("div", { class: "lab", style: "margin-top:12px" }, "Input"), schemaTable(t.inputSchema));
      root.appendChild(h("div", { class: "tool" }, head, body));
    });
  }

  function renderConnections(root) {
    root.appendChild(sublab("Connected clients", state.grants.length));
    if (!state.grants.length) {
      var why = state.viewer.restricted ? "Not shown for restricted users."
        : state.config.auth.login === "none" ? "Auth is off, so there are no OAuth clients." : "No active grants.";
      root.appendChild(h("div", { class: "empty" }, why));
    } else {
      var body = h("tbody");
      state.grants.forEach(function (g) {
        body.appendChild(h("tr", null,
          h("td", { "data-l": "client" }, h("b", null, g.clientName || hostOf(g.clientId)), h("div", { class: "sub mono" }, hostOf(g.clientId))),
          h("td", { "data-l": "user" }, g.email),
          h("td", { "data-l": "connected", title: fullTime(g.createdAt) }, ago(g.createdAt)),
          h("td", { "data-l": "expires", title: fullTime(g.expiresAt) }, until(g.expiresAt))));
      });
      root.appendChild(h("table", { class: "plain stack" },
        h("thead", null, h("tr", null, ["Client", "Signed in as", "Connected", "Expires"].map(function (x) { return h("th", null, x); }))), body));
    }
    var c = state.config;
    root.appendChild(sublab("Configuration"));
    var rows = [
      ["listen", c.listen],
      ["public_url", c.publicUrl || "—"],
      ["max_wait", dur(c.maxWaitMs)],
      ["idle_park_after", dur(c.idleParkAfterMs)],
      ["max_live_sessions", String(c.maxLiveSessions)],
      ["auth", c.auth.login + (c.auth.team ? " · team " + c.auth.team : "") + (c.auth.allowed ? " · " + plural(c.auth.allowed, "allowed email") : "") + (c.auth.email ? " · " + c.auth.email : "")],
      ["notify", (c.notify.channels.length ? c.notify.channels.join(", ") : "none") + " · nag after " + dur(c.notify.nagAfterMs)]
    ];
    var kv = h("dl", { class: "kv" });
    rows.forEach(function (r) { kv.appendChild(h("dt", null, r[0])); kv.appendChild(h("dd", null, r[1])); });
    root.appendChild(kv);
  }

  function runSearch() {
    if (!archUi.q) { archUi.results = null; archUi.error = null; lastKey = ""; render(); return; }
    getJson("/dashboard/api/history?q=" + encodeURIComponent(archUi.q)).then(function (r) {
      archUi.results = r.entries; archUi.error = null;
    }, function (err) { archUi.error = err.message; }).then(function () { lastKey = ""; render(); });
  }

  function viewPast(e) {
    if (e.state === "live") { openSession(e.session); return; }
    getJson("/dashboard/api/history?session=" + encodeURIComponent(e.id)).then(function (r) {
      archUi.viewing = e.id; archUi.summary = r.summary; archUi.error = null;
    }, function (err) { archUi.error = err.message; }).then(function () { lastKey = ""; render(); });
  }

  function renderArchive(root) {
    var input = h("input", { type: "search", value: archUi.q, placeholder: "Search past sessions", "aria-label": "Search past sessions" });
    root.appendChild(sublab("Archive", state.archive.count));
    root.appendChild(h("form", {
      class: "searchbar",
      onsubmit: function (e) { e.preventDefault(); archUi.q = input.value.trim(); runSearch(); }
    }, input, h("button", { class: "tbtn", type: "submit" }, "Search")));
    if (archUi.error) root.appendChild(h("p", { class: "note" }, archUi.error));
    var list = archUi.results || state.archive.recent;
    root.appendChild(sublab(archUi.results ? "Results" : "Newest", list.length));
    if (!list.length) {
      root.appendChild(h("div", { class: "empty" }, archUi.results ? "Nothing matches." : "Nothing archived yet."));
    } else {
      var body = h("tbody");
      list.forEach(function (e) {
        body.appendChild(h("tr", {
          class: "pick", tabindex: "0", role: "button",
          onclick: function () { viewPast(e); },
          onkeydown: function (ev) { if (ev.key === "Enter") viewPast(e); }
        },
          h("td", { "data-l": "date", title: fullTime(e.created) }, e.created.slice(0, 10)),
          h("td", { "data-l": "agent" }, agentBadge(e.agent)),
          h("td", { "data-l": "session" }, e.session + (e.state === "live" ? " (live)" : "")),
          h("td", { "data-l": "title" }, h("b", null, e.title), e.abstract ? h("div", { class: "sub" }, e.abstract) : null)));
      });
      root.appendChild(h("table", { class: "plain stack" },
        h("thead", null, h("tr", null, ["Date", "Agent", "Session", "Title"].map(function (x) { return h("th", null, x); }))), body));
    }
    if (archUi.viewing) {
      root.appendChild(sublab("Summary", archUi.viewing));
      root.appendChild(h("pre", { class: "box", text: archUi.summary }));
    }
  }

  function renderTabs() {
    var nav = clear($("tabs"));
    tabList().forEach(function (t) {
      nav.appendChild(h("button", {
        type: "button", role: "tab", "aria-selected": tab === t[0] ? "true" : "false",
        onclick: function () { tab = t[0]; lastKey = ""; render(); }
      }, t[1]));
    });
  }

  function renderKey() {
    return JSON.stringify([state.sessions, state.agents, state.workspaces, state.counts, state.draining, state.grants, state.archive, state.config, state.version, state.usage, state.catalog, state.benchmarks, modelUi, flipped, tab, rawTools, !!mcp, mcpError]) + Math.floor(nowMs() / 30000);
  }

  function render() {
    if (!state) return;
    var key = renderKey();
    renderHeader();
    if (key === lastKey) return;
    var typing = document.activeElement && document.activeElement.classList && document.activeElement.classList.contains("ans-text");
    if (typing && $("main").contains(document.activeElement)) return;
    lastKey = key;
    renderTabs();
    renderKpis();
    var hadFocus = document.activeElement && document.activeElement.id === "inactive-toggle";
    var main = clear($("main"));
    renderNow(main);
    renderSessions(main);
    renderAgents(main);
    renderUsage(main);
    if (hadFocus && $("inactive-toggle")) $("inactive-toggle").focus({ preventScroll: true });
    var tb = clear($("tabbody"));
    if (tab === "tools") renderTools(tb);
    else if (tab === "archive" && state.archive) renderArchive(tb);
    else renderConnections(tb);
  }

  function tl(el, name) { return el.querySelector(name); }

  function setStatus(kind, detail) {
    var r = $("refresh");
    r.className = "refresh " + kind;
    $("led").className = "led led-act" + (kind === "live" ? " on" : kind === "paused" ? "" : " dead");
    $("refreshText").textContent = kind === "live" ? "live · 3s" : kind === "paused" ? "paused" : kind === "denied" ? "access denied" : "offline";
    var b = $("banner");
    if (kind === "denied") { b.hidden = false; b.textContent = "Access denied. Open this page through Cloudflare Access and reload."; }
    else if (kind === "offline") { b.hidden = false; b.textContent = "Cannot reach switchboard" + (detail ? " (" + detail + ")" : "") + ". Retrying every 3 s."; }
    else b.hidden = true;
  }

  function getJson(url) {
    return fetch(url, { cache: "no-store", credentials: "same-origin", headers: { accept: "application/json" } }).then(function (res) {
      if (!res.ok) {
        var e = new Error("HTTP " + res.status);
        e.status = res.status;
        throw e;
      }
      return res.json();
    });
  }

  function fetchState() {
    return getJson("/dashboard/api/state" + (mcp ? "?tools=0" : "")).then(function (s) {
      skew = Date.parse(s.now) - Date.now();
      if (s.mcp) { mcp = s.mcp; mcpError = null; }
      else if (s.mcpError) mcpError = s.mcpError;
      state = s;
      render();
      if (drawer.name) updateDrawerHead();
    });
  }

  function evRow(e) {
    var ev = e.event;
    var kind = ev.type;
    if (kind === "tool" && drawer.tools[ev.id]) {
      var row = drawer.tools[ev.id];
      row.className = "ev e-tool t-" + ev.status;
      tl(row, ".st").textContent = ev.status;
      tl(row, ".tm").textContent = clock(e.at);
      return null;
    }
    var head = h("div", { class: "eh" }, h("span", { class: "k" }, kind === "turn_end" ? "turn end" : kind),
      h("span", { class: "tm", title: fullTime(e.at) }, clock(e.at)), h("span", null, "#" + e.seq),
      kind === "tool" ? h("span", { class: "st" }, ev.status) : null);
    var body;
    switch (kind) {
      case "prompt": body = textBody(ev.text); break;
      case "text": body = textBody(ev.text); break;
      case "tool": body = h("div", { class: "eb" }, ev.title); break;
      case "plan":
        body = h("ul", { class: "plan eb" }, ev.entries.map(function (p) { return h("li", { class: p.status }, p.content); }));
        break;
      case "request": body = h("div", { class: "eb", "data-req": ev.request.id }, pendingBlock(ev.request, false)); break;
      case "turn_end":
        body = h("div", { class: "eb" }, ev.stopReason +
          (ev.costUsd !== undefined ? " · " + money(ev.costUsd) : "") +
          (ev.tokens ? " · " + tokenLine(ev.tokens) : ""));
        break;
      case "error": body = h("div", { class: "eb" }, (ev.fatal ? "fatal: " : "") + ev.message); break;
      case "session": body = h("div", { class: "eb mono" }, "agent session " + ev.agentSessionId); break;
      default: body = h("div", { class: "eb" }, ev.text || JSON.stringify(ev));
    }
    var li = h("li", { class: "ev e-" + kind + (kind === "tool" ? " t-" + ev.status : "") }, head, body);
    if (kind === "tool") drawer.tools[ev.id] = li;
    return li;
  }

  function textBody(text) {
    var LIMIT = 700;
    var body = h("div", { class: "eb" });
    if (text.length <= LIMIT) { body.textContent = text; return body; }
    var short = true;
    body.textContent = text.slice(0, LIMIT) + "…";
    var btn = h("button", { class: "more", type: "button" }, "Show more (" + text.length + " chars)");
    var wrap = h("div", null, body, btn);
    btn.addEventListener("click", function () {
      short = !short;
      body.textContent = short ? text.slice(0, LIMIT) + "…" : text;
      btn.textContent = short ? "Show more (" + text.length + " chars)" : "Show less";
    });
    var holder = h("div", { class: "eb", style: "white-space:normal" }, wrap);
    return holder;
  }

  function updateDrawerHead() {
    var s = sessionByName(drawer.name);
    if (!s || !drawer.detail) return;
    drawerMeta(drawer.detail);
  }

  function drawerMeta(s) {
    var head = clear($("dhead"));
    head.appendChild(h("span", { class: "livedot" + (s.live ? " on" : ""), title: s.live ? "process running" : "no process" }));
    head.appendChild(h("span", { class: "name" }, s.name));
    head.appendChild(pill(s.state, s.unreachable));
    head.appendChild(h("span", { class: "sp" }));
    head.appendChild(h("button", { class: "x", type: "button", "aria-label": "Close", onclick: closeDrawer }, "×"));
    var meta = clear($("dmeta"));
    meta.appendChild(h("div", { class: "dtitle" }, s.title));
    var kv = h("dl", { class: "kv" });
    [["agent", s.agent + (driverOf(s.agent) ? " (" + driverOf(s.agent) + ")" : "")],
      ["workspace", s.workspace], ["cwd", s.cwd], ["model", s.model || "agent default"],
      ["owner", s.owner || null],
      ["created", fullTime(s.createdAt) + " (" + ago(s.createdAt) + ")"],
      ["updated", fullTime(s.updatedAt) + " (" + ago(s.updatedAt) + ")"],
      ["process", s.live ? "running" : "none"]].forEach(function (r) {
      if (r[1] === null) return;
      kv.appendChild(h("dt", null, r[0]));
      kv.appendChild(h("dd", null, r[1]));
    });
    meta.appendChild(kv);
    var pendingKey = s.pending ? s.pending.id : "";
    if (drawer.pendingKey === pendingKey) return;
    drawer.pendingKey = pendingKey;
    var pend = clear($("dpending"));
    if (s.pending) {
      pend.appendChild(pendingBlock(s.pending, false, s.name));
      pend.appendChild(h("div", { class: "sub mono", style: "margin-top:4px" }, "request id " + s.pending.id));
    }
  }

  function subRow(a) {
    var running = a.status === "running";
    var end = a.endedAt ? Date.parse(a.endedAt) : nowMs();
    var meta = [a.agentType, a.model].filter(Boolean).join(" · ");
    return h("li", { class: "sub-row " + (running ? "run" : a.status) },
      h("div", { class: "sd" }, a.description || "subagent"),
      h("div", { class: "sm" },
        h("span", { class: "pill s-" + a.status }, a.status),
        meta ? h("span", null, meta) : null,
        h("span", { title: fullTime(a.startedAt) }, "started " + clock(a.startedAt)),
        h("span", null, (running ? "running " : "took ") + dur(Math.max(0, end - Date.parse(a.startedAt))))));
  }

  function renderSubagents(list) {
    var box = clear($("dsubs"));
    if (!list || !list.length) return;
    var running = list.filter(function (a) { return a.status === "running"; }).length;
    box.appendChild(sublab("Subagents", running + " running · " + list.length + " shown"));
    box.appendChild(h("ul", { class: "subs" }, list.map(subRow)));
  }

  function renderQueue(list) {
    var box = clear($("dqueue"));
    if (!list || !list.length) return;
    box.appendChild(sublab("Queued messages", list.length + " waiting for the next turn"));
    box.appendChild(h("ul", { class: "queue" }, list.map(function (q, i) {
      return h("li", { class: "q-row" },
        h("div", { class: "qm" }, "#" + (i + 1) + " · queued " + clock(q.at)),
        h("div", null, q.text));
    })));
  }

  function fetchDetail() {
    var d = drawer;
    var name = d.name;
    var url = "/dashboard/api/sessions/" + encodeURIComponent(name) + (d.lastSeq > 0 ? "?since=" + d.lastSeq : "");
    return getJson(url).then(function (res) {
      if (d.name !== name) return;
      d.detail = res.session;
      d.missing = false;
      drawerMeta(res.session);
      renderSubagents(res.subagents);
      renderQueue(res.queue);
      var body = $("dbody");
      var stick = !d.loaded || body.scrollHeight - body.scrollTop - body.clientHeight < 60;
      var list = $("timeline");
      if (res.truncated && !d.truncated) {
        d.truncated = true;
        $("dnote").textContent = "Earlier events are not shown (latest " + res.events.length + " of " + res.lastSeq + ").";
      }
      res.events.forEach(function (e) {
        if (d.seen[e.seq]) return;
        d.seen[e.seq] = true;
        var row = evRow(e);
        if (row) list.appendChild(row);
        d.lastSeq = Math.max(d.lastSeq, e.seq);
      });
      syncTimelineAnswers();
      if (!res.events.length && !d.loaded) $("dnote").textContent = "No events yet.";
      else if (res.events.length && !res.truncated && !d.truncated) $("dnote").textContent = "";
      d.loaded = true;
      if (stick) body.scrollTop = body.scrollHeight;
      if (res.hasMore) return fetchDetail();
    }).catch(function (err) {
      if (d.name !== name) return;
      if (err.status === 404) {
        d.missing = true;
        $("dnote").textContent = "This session no longer exists or is not visible to you.";
      } else throw err;
    });
  }

  function openDrawer(name) {
    if (drawer.name === name) return;
    drawer = { name: name, lastSeq: 0, seen: {}, tools: {}, loaded: false, truncated: false, missing: false, detail: null, pendingKey: null };
    clear($("timeline"));
    $("dnote").textContent = "Loading…";
    var s = sessionByName(name);
    clear($("dhead")).appendChild(h("span", { class: "name" }, name));
    $("dhead").appendChild(h("span", { class: "sp" }));
    $("dhead").appendChild(h("button", { class: "x", type: "button", "aria-label": "Close", onclick: closeDrawer }, "×"));
    clear($("dmeta"));
    clear($("dpending"));
    clear($("dsubs"));
    clear($("dqueue"));
    if (s) drawer.detail = s;
    $("scrim").classList.add("open");
    $("drawer").classList.add("open");
    $("drawer").removeAttribute("inert");
    document.body.classList.add("locked");
    fetchDetail().then(function () { $("drawer").querySelector(".x").focus(); }).catch(function () {});
  }

  function closeDrawer() {
    if (location.hash.indexOf("#session/") === 0) location.hash = "#" + tab;
    else hideDrawer();
  }

  function hideDrawer() {
    if (!drawer.name) return;
    drawer.name = null;
    $("scrim").classList.remove("open");
    $("drawer").classList.remove("open");
    $("drawer").setAttribute("inert", "");
    document.body.classList.remove("locked");
  }

  function route() {
    var hash = location.hash;
    if (hash.indexOf("#session/") === 0) {
      openDrawer(decodeURIComponent(hash.slice(9)));
      return;
    }
    hideDrawer();
    var t = hash.slice(1);
    if (tabList().some(function (x) { return x[0] === t; }) && t !== tab) { tab = t; lastKey = ""; render(); }
  }

  function tick() {
    if (busy) return;
    busy = true;
    var p = fetchState();
    if (drawer.name) p = p.then(fetchDetail);
    p.then(function () { setStatus("live"); }, function (err) {
      setStatus(err.status === 403 ? "denied" : "offline", err.message);
    }).then(function () { busy = false; schedule(); });
  }

  function schedule() {
    clearTimeout(timer);
    if (document.hidden) { setStatus("paused"); return; }
    timer = setTimeout(tick, POLL_MS);
  }

  document.addEventListener("visibilitychange", function () {
    if (document.hidden) { clearTimeout(timer); setStatus("paused"); }
    else { clearTimeout(timer); tick(); }
  });
  document.addEventListener("keydown", function (e) { if (e.key === "Escape" && drawer.name) closeDrawer(); });
  $("scrim").addEventListener("click", closeDrawer);
  window.addEventListener("hashchange", route);

  $("drawer").setAttribute("inert", "");
  var first = location.hash.slice(1);
  if (TABS.some(function (x) { return x[0] === first; })) tab = first;
  tick();
  route();
})();
__LOGIN_JS__
</script>
</body>
</html>
`;

export const DASHBOARD_HTML = TEMPLATE.replaceAll("__TOUCH_ICON__", TOUCH_ICON)
  .replaceAll("__FAVICON__", FAVICON)
  .replace("__LOGIN_CSS__", () => LOGIN_CSS)
  .replace("__LOGIN_HTML__", () => LOGIN_HTML)
  .replace("__LOGIN_JS__", () => LOGIN_JS);
