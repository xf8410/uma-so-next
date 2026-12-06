#!/usr/bin/env python3
import sys
from pathlib import Path


A1 = "        push_to_app(&init_summary);"
N1 = """        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            push_to_app(&init_summary);
        }));"""

A2 = "            push_to_app(&summary);"
N2 = """            // ci_patch34: 捕获循环推送中的 panic。
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                push_to_app(&summary);
            }));"""

AUDIT = r'''
#[derive(Clone, Copy)]
struct AuditDecision { turn:i32, tag:i32, hash:u64, raced:bool }
#[derive(Default)]
struct OmakaseAudit { epoch:i32, last_turn:i32, rows:Vec<AuditDecision> }
static OMAKASE_AUDIT: std::sync::OnceLock<std::sync::Mutex<OmakaseAudit>> = std::sync::OnceLock::new();
fn omakase_audit() -> &'static std::sync::Mutex<OmakaseAudit> {
    OMAKASE_AUDIT.get_or_init(Default::default)
}
fn audit_frame(epoch:i32,turn:i32,frame:&str) {
    if epoch<=0 || turn<0 { return; }
    let races=extract_json_array(frame,"\"raceHistory\"");
    let Ok(mut a)=omakase_audit().lock() else { return; };
    if epoch!=a.epoch || turn<a.last_turn { a.rows.clear(); }
    a.epoch=epoch; a.last_turn=turn;
    if let Some(list)=races {
        for t in list.trim_start_matches('[').trim_end_matches(']').split(',').filter_map(|s|s.trim().parse::<i32>().ok()) {
            if t<turn { if let Some(row)=a.rows.iter_mut().find(|r|r.turn==t) {row.raced=true;} }
        }
    }
}
fn audit_choice(epoch:i32,turn:i32,tag:i32,hash:u64) {
    let Ok(mut a)=omakase_audit().lock() else { return; };
    if epoch<=0 || hash==0 || epoch!=a.epoch || turn!=a.last_turn {return;}
    let row=AuditDecision{turn,tag,hash,raced:false};
    if let Some(prev)=a.rows.last_mut(){if prev.turn==turn {if !prev.raced {*prev=row;} return;}}
    if a.rows.len()>=96 {a.rows.remove(0);} a.rows.push(row);
}
fn omakase_audit_json()->String {
    let (epoch,rows)={let Ok(a)=omakase_audit().lock() else{return String::from("{\"ok\":false}");};(a.epoch,a.rows.clone())};
    let records=rows.iter().map(|r|{
        let (actual,verdict)=if !r.raced {("null","unverified")} else if r.tag==3000 {("3000","match")}else{("3000","mismatch")};
        format!(r#"{{"turn":{},"state_hash":"0x{:x}","expected_tag":{},"executed_tag":{},"race_program_id":null,"verdict":"{}"}}"#,r.turn,r.hash,r.tag,actual,verdict)
    }).collect::<Vec<_>>().join(",");
    let training=ACTION_STATE.try_lock().ok().map(|s|format!(r#"{{"sequence":{},"sub_id":{},"result_type":{},"verdict":"unverified"}}"#,s.sequence,s.training_sub_id,s.training_result)).unwrap_or_else(||"null".into());
    format!(r#"{{"ok":true,"epoch":{},"source":"race_history","records":[{}],"last_training_result":{}}}"#,epoch,records,training)
}
'''

def fail(message):
    print("::error::ci_patch34: " + message, file=sys.stderr)
    return 1


def main():
    path = Path("src/lib.rs")
    try:
        s = path.read_text(encoding="utf-8")
        if "fn omakase_audit_json()" in s:
            return 0
        n1 = s.count(A1)
        if n1 > 1 or s.count(A2) != 1:
            return fail('push anchors changed')
        if n1 == 1:
            s = s.replace(A1, N1, 1)
        s = s.replace(A2, N2, 1)
        anchors = ['    let active_limit: usize = if unified_10slot { 10 } else { 5 };',
                   '    let best_slot = mt_slot(decision.chosen_tag);',
                   '    let best_is_non_train = matches!(best_slot, Some(10..=14));',
                   '    for i in 0..MT_W.len() {\n        MT_W[i].store(next_w[i], Release);']
        if any(s.count(k) != 1 for k in anchors):
            return fail('exclusive weights: publication anchors changed')
        a, b, c, d = [s.index(k) for k in anchors]
        if not a < b < c < d:
            return fail('exclusive weights: unexpected publication block')
        s = s[:a+len(anchors[0])] + '\n' + s[b:c+len(anchors[2])] + '''
    let Some(slot) = best_slot.filter(|_| best_is_train || best_is_non_train) else {
        MT_STATE.store(0, Release);
        MT_CHOSEN_TAG.store(-1, Release);
        mt_set_err(format!("unmapped or inactive AI action: {}", decision.chosen_tag));
        return;
    };
    let mut next_w = [MT_SUPPRESS_WEIGHT; 15];
    next_w[slot] = MT_BEST_WEIGHT;
    if !matsuri_bridge::is_observe_only() { audit_choice(eff_epoch,decision.turn,decision.chosen_tag,eff_hash); }

''' + s[d:]
        for old,new in [('    let has_real_festa = frame.contains("festa_dataset_live");','    audit_frame(eff_epoch,eff_turn,&frame);\n    let has_real_festa = frame.contains("festa_dataset_live");'), ('    "/api/ai/matsuri",','    "/api/ai/audit",\n    "/api/ai/matsuri",'), ('} else if path == "/api/ai/matsuri" {','} else if path == "/api/ai/audit" {\n        omakase_audit_json()\n    } else if path == "/api/ai/matsuri" {')]:
            if s.count(old)!=1: return fail('native audit anchor changed: '+old)
            s=s.replace(old,new,1)
        path.write_text(s+AUDIT, encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        return fail("读写 %s 失败：%s" % (path, exc))
    print("ci_patch34: OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())