const { chromium } = require('playwright'); const path=require('path'); const fs=require('fs'); const {spawn}=require('child_process');
const PORT=8767, ORIGIN=`http://127.0.0.1:${PORT}`, NEW=require('path').resolve(__dirname,'../../ui/scripts/opaque-client');
(async()=>{
 const srv=spawn(process.env.HARNESS,[String(PORT)],{stdio:'inherit'}); await new Promise(r=>setTimeout(r,1500));
 const b=await chromium.launch(); const p=await (await b.newContext()).newPage();
 await p.route('**/new/**',r=>{const n=new URL(r.request().url()).pathname.slice(5);r.fulfill({path:path.join(NEW,n),contentType:n.endsWith('.wasm')?'application/wasm':'application/javascript'});});
 await p.goto(ORIGIN+'/health');
 const out=await p.evaluate(async()=>{
  const m=await import('/new/hmmly_auth_wasm.js'); await m.default({module_or_path:'/new/hmmly_auth_wasm_bg.wasm'}); m.init(); m.set_password_policy(8,null);
  const enc=s=>new TextEncoder().encode(s);
  const post=async(p,body)=>{const r=await fetch(p,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});return {status:r.status,body:await r.json().catch(()=>({}))};};
  const id='id-reg-key-'+'x'.repeat(30), pw='pässwörd ✓ 1';
  const s=await post('/register/start',{id,request:m.register_start(enc(pw))});
  const fin=m.register_finish_with_key(enc(pw),s.body.response);
  const st=(await post('/register/finish',{id,upload:fin.upload})).status;
  const ls=await post('/login/start',{id,request:m.login_start(enc(pw))});
  const lf=m.login_finish(enc(pw),ls.body.response);
  const f=await post('/login/finish',{stateToken:ls.body.stateToken,finalization:lf.finalization});
  return {st, login:f.status, typeFin:typeof fin.exportKey, typeLogin:typeof lf.exportKey, same: fin.exportKey===lf.exportKey, len: atob(fin.exportKey).length};
 });
 console.log(JSON.stringify(out)); await b.close(); srv.kill(); process.exit(out.same&&out.login===200&&out.len===64?0:1);
})();
