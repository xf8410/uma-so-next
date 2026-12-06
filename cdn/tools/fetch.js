// uma CDN fetcher (JP) — zero-dep node, 走日区代理拿 prd-storage-app-umamusume 资源
// 用法: node fetch.js get <path> | node fetch.js bulk <index.csv>
// index.csv 每行: <path[,size]>  例: Manifest/Windows/xx/XXXX...,12345
const net=require('net'),tls=require('tls'),fs=require('fs'),path=require('path');
const BASE=process.env.UMA_BASE||'https://prd-storage-app-umamusume.akamaized.net/dl/resources/';
const OUT=process.env.UMA_OUT||path.join(__dirname,'..','data');
const CONC=+process.env.UMA_CONC||8;
const UA='UnityPlayer/2022.3.62f1 (UnityWebRequest/1.0, libcurl/8.10.1-DEV)';
const NODES=[
 {host:'8.209.255.13',port:3128,kind:'http'},
 {host:'45.77.27.98',port:10801,kind:'socks'},
 {host:'160.251.176.185',port:1080,kind:'socks'}
];
function conn(n,host){return new Promise((res,rej)=>{
 const s=net.connect({host:n.host,port:n.port});s.setNoDelay(true);
 const bad=e=>{try{s.destroy()}catch(_){}rej(e)};s.on('error',bad);
 s.on('connect',()=>{n.kind==='http'
  ?s.write(`CONNECT ${host}:443 HTTP/1.1\r\nHost: ${host}:443\r\nUser-Agent: ${UA}\r\nProxy-Connection: keep-alive\r\n\r\n`)
  :s.write(Buffer.from([5,1,0]))});
 let a='',st=0,b=Buffer.alloc(0);
 const on=d=>{
  if(n.kind==='http'){a+=d.toString('latin1');const i=a.indexOf('\r\n\r\n');if(i<0)return;
   s.removeListener('data',on);const c=+(a.split(' ')[1]||0);return c===200?res(s):bad(new Error('proxy '+c));}
  b=Buffer.concat([b,d]);
  if(st===0){if(b.length<2)return;if(b[1])return bad(new Error('socks auth'));b=Buffer.alloc(0);st=1;
   s.write(Buffer.concat([Buffer.from([5,1,0,3,host.length]),Buffer.from(host),Buffer.from([1,0xBB])]));return;}
  if(b.length<4)return;if(b[1])return bad(new Error('socks rep '+b[1]));
  const at=b[3],need=4+(at===1?4:at===3?1+b[4]:16)+2;if(b.length<need)return;
  s.removeListener('data',on);res(s);};
 s.on('data',on);});}
function dechunk(b){const o=[];let p=0;while(p<b.length){const e=b.indexOf('\r\n',p);if(e<0)break;
 const n=parseInt(b.slice(p,e).toString(),16);if(!n||isNaN(n))break;p=e+2;o.push(b.slice(p,p+n));p+=n+2}
 return Buffer.concat(o);}
function one(url,n,to=60000){return new Promise((res,rej)=>{
 const u=new URL(url),H=u.hostname;let done=0;
 const t0=setTimeout(()=>{if(!done){done=1;rej(new Error('timeout'))}},to);
 (async()=>{const sock=await conn(n,H);
  const t=tls.connect({socket:sock,servername:H,rejectUnauthorized:false});
  t.on('error',e=>{if(!done){done=1;clearTimeout(t0);rej(e)}});
  t.on('secureConnect',()=>t.write(`GET ${u.pathname}${u.search} HTTP/1.1\r\nHost: ${H}\r\nUser-Agent: ${UA}\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n`));
  let raw=Buffer.alloc(0);t.on('data',d=>{raw=Buffer.concat([raw,d])});
  const fin=()=>{if(done)return;done=1;clearTimeout(t0);
   const i=raw.indexOf('\r\n\r\n');if(i<0)return rej(new Error('no hdr'));
   const h=raw.slice(0,i).toString('latin1'),code=+(h.split(' ')[1]||0);
   let body=raw.slice(i+4);if(/chunked/i.test(h))body=dechunk(body);res({code,body});};
  t.on('end',fin);t.on('close',fin);
 })().catch(e=>{if(!done){done=1;clearTimeout(t0);rej(e)}});});}
async function get(url){
 let err;for(const n of NODES){for(let i=0;i<3;i++){try{
   const r=await one(url,n);if(r.code===200||r.code===404)return r;err=new Error('HTTP '+r.code);
  }catch(e){err=e}}}throw err;}
const save=(rel,buf)=>{const p=path.join(OUT,rel);fs.mkdirSync(path.dirname(p),{recursive:true});fs.writeFileSync(p,buf);return p;};
(async()=>{const [cmd,arg]=process.argv.slice(2);fs.mkdirSync(OUT,{recursive:true});
 if(cmd==='get'){const rel=arg.replace(/^\/+/,'').replace(/^dl\/resources\//,'');
  const r=await get(BASE+rel);console.log('HTTP',r.code,r.body.length+'B');if(r.code===200)console.log(save(rel,r.body));return;}
 if(cmd==='bulk'){const lines=fs.readFileSync(arg,'utf8').split(/\r?\n/).filter(l=>l.trim()&&!l.startsWith('#'));
  let ok=0,skip=0,bad=0,i=0;
  await Promise.all(Array.from({length:CONC},async()=>{while(i<lines.length){
   const [rel,size]=lines[i++].split(/[,\t]/).map(s=>s&&s.trim());
   const dst=path.join(OUT,rel);
   if(size&&fs.existsSync(dst)&&fs.statSync(dst).size===+size){skip++;continue;}
   try{const r=await get(BASE+rel);if(r.code!==200){bad++;console.log('FAIL',r.code,rel);continue;}
    fs.mkdirSync(path.dirname(dst),{recursive:true});fs.writeFileSync(dst,r.body);ok++;
    if(ok%50===0)console.log(`ok=${ok} skip=${skip} bad=${bad}/${lines.length}`);
   }catch(e){bad++;console.log('ERR',rel,e.message);}}}));
  console.log(`done ok=${ok} skip=${skip} bad=${bad}`);return;}
 console.log('usage: node fetch.js get <path> | bulk <index.csv>');
})();