const fs = require('fs'), path = require('path'), cp = require('child_process');
// Run with Node, a CLI (or standalone Rust harness with --api) and Icarus.
// The same fixed stream generates the multiplication controls. Every
// difference must match the independent IEEE 1364-2005 Table 5-6 result.
if (process.argv.length < 5) throw Error("usage: node power.cjs rspice iverilog vvp [--api] [--replace-power]");
const rspice = path.resolve(process.argv[2]);
const iverilog = path.resolve(process.argv[3]);
const vvp = path.resolve(process.argv[4]);
const replacePower = process.argv.includes("--replace-power");
const scratch = fs.mkdtempSync(path.join(require("node:os").tmpdir(),"digital-"));
const origin = process.cwd();
process.chdir(scratch);
let seed=1098547;
const rand=n=>((seed=(Math.imul(seed,1664525)+1013904223)>>>0) >>> 8) % n;
const pick=ls=>ls[rand(ls.length)];
let leaf = ["a","b","c","d","e","f","g","h","i","j","k","m","c[5:2]","d[3 +: 2]","a[1]","b[1]","$signed(c)","$unsigned(b)","k[11 +: 23]","k[31:0]"];
let ops="+ - * / % == === !== != < <= >= > << >>> >> & | ^ ~^ && || **".split(" ");
let unary="+ - ~ ! & | ^ ~^ ~& ~|".split(" ");
function expr(depth) {
  if(!depth) return pick(leaf);
  let e=expr(depth-1);
  switch(rand(14)) {
    case 0: return "$signed("+e+")";
    case 1: return "$unsigned("+e+")";
    case 2: return "("+pick(unary)+" "+e+")";
    case 3: return "{"+e+", "+pick(leaf)+"}";
    case 4: return "("+pick(leaf)+" ? "+e+" : "+expr(depth-1)+")";
    default:return "("+e+" "+pick(ops)+" "+expr(depth-1)+")";
  }
}
let header=[
"module top;",
" reg [4:0] a; reg signed [3:0] b; reg [7:0] c; reg signed [5:0] d;",
" reg [11:0] e; reg signed [9:0] f; reg [3:0] g; reg signed [7:0] h;",
" reg i; reg signed [1:0] j; reg signed [72:0] k; reg [68:0] m; reg signed [79:0] q; reg [6:0] r;",
" initial begin",
" a=31;b=-5;c=255;d=-2;e=235;f=-404;g=4'bxz10;h=8'hf9;i=1'bx;j=-1;",
" k=73'h1b2dd91fda977349ce1; m=69'h1bd9d7413d201fcabb;"];
const run=(file,args)=>{
 const res=cp.spawnSync(file,args,{encoding:"utf-8",timeout:30000});
 if(res.status!==0){ throw Error(res.stderr+" "+res.error); }
 return res.stdout.trim().split(/\r?\n/);
};
const wideExponent = BigInt.asIntN(73, 0x1b2dd91fda977349ce1n);
const signedM = BigInt.asIntN(69, 0x1bd9d7413d201fcabbn);
const negative = (base, exponent) => {
  if (exponent >= 0n || base === 0n) throw Error("unexpected operand for reduced case");
  return base === 1n ? 1n : base === -1n ? (exponent & 1n ? -1n : 1n) : 0n;
};
const bits = (value,width) => BigInt.asUintN(width, value).toString(2).padStart(width,"0");
// [width, independently evaluated complete expression, Icarus 13 output].
// A newer Icarus may agree on some or all of these. Reject every other value.
const known = new Map([
  [2085,[80, BigInt(negative(3n,-404n) <= 0n), 0n]],
  [2392,[80, negative(1n,signedM), 0n]],
  [2418,[80, BigInt(negative(255n,-2n) >= 1n), 1n]],
  [2686,[80, (404n-7n) >> BigInt(negative(15n,-5n) !== 0n), 198n]],
  [3037,[80, negative(15n,-1n) - 1n/235n, 15n]],
  [3643,[80, BigInt(0n >= BigInt(negative(31n,wideExponent) === 0n)), 1n]],
  [3827,[7, BigInt((~(negative(31n,-7n)^31n)&31n)>0n), 1n]],
  [5001,[7, (1n >> (1241n >> negative(31n,-1n))) - 1n, 0n]],
  [5218,[80, negative(-1n,wideExponent) - signedM, -signedM]],
]);
let n=0,err=0,checked=0;
try {
for(let batch=0;batch<35;batch++) {
 let cases=Array.from({length:150},()=>{ let out=pick(["q","r"]);return out+"="+expr(1+rand(4))+'; $display("%b",'+out+');' });
 if(replacePower) cases = cases.map(x=>x.replaceAll("**","*"));
 fs.writeFileSync("scratch.v",[...header,...cases,"end endmodule"].join("\n"));
 run(iverilog,["-g2005","-gstrict-expr-width","-o","scratch.vvp","scratch.v"]);
 const ref=run(vvp,["scratch.vvp"]);
 const args = process.argv.includes("--api") ? ["scratch.v"] : ["--isolated","hdl","run","--top","top","scratch.v"];
 const got=run(rspice,args).filter(x=>!x.startsWith("Testbench "));
 if(ref.length!=cases.length||got.length!=ref.length) throw Error("Length mismatch: "+ref.length+" "+got.length+"\n"+got.slice(0,2));
 cases.forEach((c,i)=>{
   n++;
   const entry = !replacePower && known.get(n);
   if (entry) {
     const [width, expected, prior] = entry;
     if (got[i] !== bits(expected,width) || ![expected,prior].some(x=>ref[i]===bits(x,width))) {
       throw Error("unexpected power result at "+n+" "+c+" icarus="+ref[i]+" rspice="+got[i]);
     }
     checked++;
   }
   if (ref[i] !== got[i]) {
     if (!entry) throw Error("new difference at "+n+" "+c+" icarus="+ref[i]+" rspice="+got[i]);
     err++;
     console.log(n+" "+c+" icarus="+ref[i]+" rspice="+got[i]);
   }
 });
}
if(n !== 5250 || checked !== (replacePower ? 0 : known.size)) throw Error("incomplete differential");
console.log("n="+n+" classified="+err+" unexpected=0 controls="+replacePower);
} finally {
    process.chdir(origin);
    fs.rmSync(scratch,{recursive:true,force:true});
}

