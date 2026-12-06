// Run on the Android device: node tools/audit-omakase.mjs > run.jsonl
// Offline checks: node tools/audit-omakase.mjs --test
import assert from 'node:assert/strict';
const int = Number.isSafeInteger;
function candidate(m) {
  if (!m.enabled || m.observe_only || !m.ready || m.state !== 1 || !int(m.turn) || m.turn !== m.cur_turn || !int(m.epoch) || m.epoch <= 0 || m.epoch !== m.cur_epoch || !m.state_hash || m.state_hash === '0x0' || m.state_hash !== m.cur_hash || !int(m.chosen_tag)) return null;
  return {epoch:m.epoch, turn:m.turn, hash:m.state_hash, tag:m.chosen_tag};
}
function classify(c,a) {
  // A result sub_id (often 1) is not an executed command. Never infer the
  // selected race from the AI tag or associate an unlabelled result by timing.
  if (!c || a.epoch !== c.epoch || a.turn !== c.turn || a.state_hash !== c.hash || !int(a.executed_tag)) return 'unverified';
  return a.executed_tag === c.tag ? 'match' : 'mismatch';
}
if (process.argv.includes('--test')) {
  const m={enabled:true,ready:true,state:1,turn:2,cur_turn:2,epoch:5,cur_epoch:5,state_hash:'0x25',cur_hash:'0x25',chosen_tag:3000};
  const c=candidate(m); assert.equal(c.tag,3000); assert.equal(candidate({...m,cur_turn:3}),null); assert.equal(candidate({...m,cur_hash:'0x26'}),null);
  assert.equal(classify(c,{sequence:1,raw_command_id:1}), 'unverified');
  const a={turn:2,epoch:5,state_hash:'0x25',executed_tag:3000}; assert.equal(classify(c,a),'match'); assert.equal(classify(c,{...a,executed_tag:3001}),'mismatch'); assert.equal(classify(c,{...a,epoch:6}),'unverified'); console.log('ok');
} else {
  const out=(kind,fields)=>console.log(JSON.stringify({at:new Date().toISOString(),kind,...fields}));
  const get=async p=>{const r=await fetch('http://127.0.0.1:18765/'+p,{signal:AbortSignal.timeout(2000)}); if(!r.ok) throw Error('HTTP '+r.status); return r.json();};
  const history=new Map(); let lastChoice='',lastSeq=null,down=false;
  while(true){
    try {
      const m=await get('api/ai/matsuri'); const c=candidate(m);
      if(c){const key=JSON.stringify([c.epoch,c.turn,c.hash]); history.set(key,c); if(history.size>512) history.delete(history.keys().next().value); const signature=JSON.stringify(c); if(signature!==lastChoice) out('choice',c); lastChoice=signature;}
      else if(lastChoice!=='pending'){out('pending',{turn:m.cur_turn??null,decision_turn:m.turn??null}); lastChoice='pending';}
      const a=await get('action/latest'); if(int(a.sequence) && a.sequence!==lastSeq){
        if(lastSeq!==null && a.sequence>lastSeq){const d=history.get(JSON.stringify([a.epoch,a.turn,a.state_hash])); out('action',{seq:a.sequence,skipped:a.sequence-lastSeq-1,turn:a.turn??null,epoch:a.epoch??null,source:a.source??null,raw_command_id:a.raw_command_id??null,observed_action:a.action??null,expected_tag:d?.tag??null,executed_tag:a.executed_tag??null,race_program_id:int(a.race_program_id)&&a.race_program_id>0?a.race_program_id:null,verdict:classify(d,a)});}
        lastSeq=a.sequence;
      } down=false;
    }catch(e){if(!down)out('disconnected',{reason:String(e.message)}); down=true;lastSeq=null;lastChoice='';history.clear();}
    if(process.argv.includes('--once')) break;
    await new Promise(r=>setTimeout(r,1000));
  }
}