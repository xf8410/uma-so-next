from pathlib import Path
import sys

p = Path('src/lib.rs')
s = p.read_text()

# ---------------------------------------------------------------------------
# 幂等守卫（2026-12-04 修）
#
# 原来这个脚本是「无条件把 journal 块追加到文件末尾」。ci_patch26 的 CHAIN 里带了
# 它，链上又有别的步骤会再调一次，于是同一个文件里出现两份
# `#[derive(Clone,PartialEq)] struct JournalRow { ... }`，
# cargo check 直接报：
#   error[E0119]: conflicting implementations of trait `PartialEq` for type `JournalRow`
#   --> src/lib.rs:31083:16
# 整条统一构建线就是卡在这一处 —— 不是功能问题，是补丁不幂等。
#
# 守卫放在最前面：文件里已经有 JournalRow 就认为已应用，直接正常退出（code 0），
# 让调用方（ci_patch26 的 runpy 循环）继续往下走，而不是抛错。
# ---------------------------------------------------------------------------
if 'struct JournalRow' in s:
    print('ci_turn_journal: 已应用（检测到 JournalRow），跳过')
    sys.exit(0)


def one(a, b):
    global s
    if s.count(a) != 1:
        raise ValueError('journal anchor: ' + a)
    s = s.replace(a, b, 1)


a = 'let blue_sparks = resolve_blue_sparks_cached(sm_chara_id, lim, turn);'
one(a, r'''let learned = mt_read_chara_skill_state(chara);
    let mut ids:Vec<_>=learned.acquired_ids.into_iter().collect(); ids.sort_unstable();
    let story_obj_field=if ids.is_empty(){story_obj_field}else{format!("{},\"journalSkillIds\":[{}]",story_obj_field,ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))};
    ''' + a)
a = 'audit_choice(eff_epoch,decision.turn,decision.chosen_tag,eff_hash);'
one(a, a + r''' if eff_turn==decision.turn && extract_json_int(&frame,"\"turn\"")==Some(i64::from(eff_turn)) { journal_record(eff_epoch,eff_turn,&frame,decision.action_desc.clone(),decision.turn_luck,decision.total_luck); }''')
s += r'''
#[derive(Clone,PartialEq)]
struct JournalRow {t:i32,pt:Option<i64>,ids:Option<Vec<i32>>,race:Vec<i32>,act:String,l:Option<f64>,sum:Option<f64>}
fn journal_record(e:i32,t:i32,f:&str,act:String,l:Option<f64>,sum:Option<f64>){
 use std::sync::{OnceLock,mpsc};
 static TX:OnceLock<Option<mpsc::Sender<(i32,JournalRow)>>>=OnceLock::new();
 let Some(tx)=TX.get_or_init(||{let (tx,rx)=mpsc::channel();std::thread::Builder::new().name("uma-turn-log".into()).spawn(move||journal_worker(rx)).ok().map(|_|tx)})else{return};
 let arr=|k:&str|extract_json_array(f,k).and_then(|a|a.trim_matches(&['[',']'][..]).split(',').filter(|v|!v.trim().is_empty()).map(|v|v.trim().parse::<i32>().ok()).collect::<Option<Vec<_>>>());
 let _=tx.send((e,JournalRow{t,pt:extract_json_int(f,"\"skillPt\""),ids:arr("\"journalSkillIds\""),race:arr("\"raceHistory\"").unwrap_or_default(),act,l,sum}));
}
fn journal_worker(rx:std::sync::mpsc::Receiver<(i32,JournalRow)>){
 use std::{fs,path::PathBuf,time::{SystemTime,UNIX_EPOCH}};
 let mut rows:Vec<JournalRow>=Vec::new();let mut epoch=0;let mut path:Option<PathBuf>=None;
 for(e,r) in rx{if e<=0 || !(0..=78).contains(&r.t){continue;}if epoch!=e || rows.last().is_some_and(|p|p.t>r.t){epoch=e;rows.clear();path=None;}
 if rows.last()==Some(&r)&&path.is_some(){continue;}if rows.last().is_some_and(|p|p.t==r.t){rows.pop();}rows.push(r);
 if path.is_none(){let stamp=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();for dir in ["/sdcard/Download/UmaMatsuri","/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/turn_logs"]{let d=PathBuf::from(dir);let f=d.join(format!("matsuri-{stamp}-{e}.txt"));if fs::create_dir_all(d).is_ok()&&fs::OpenOptions::new().write(true).create_new(true).open(&f).is_ok(){path=Some(f);break;}}}
 let Some(f)=&path else{unsafe{ura_log(2,"turn journal: no writable folder")};continue};let mut txt=String::from("Matsuri 育成记录 | T0 为游戏第1回合。Pt为净变化；— 表示缺少观测。\n");
 let score=|x:Option<f64>|x.filter(|v|v.is_finite()).map(|v|format!("{v:+.2}")).unwrap_or_else(||"—".into());
 for(i,p)in rows.iter().enumerate(){let n=rows.get(i+1).filter(|n|n.t==p.t+1);let diff=n.and_then(|n|n.pt.zip(p.pt)).map(|(b,a)|format!("{:+}",b-a)).unwrap_or_else(||"—".into());let skills=n.and_then(|n|n.ids.as_ref().zip(p.ids.as_ref())).map(|(b,a)|{let v=b.iter().filter(|id|!a.contains(id)).map(ToString::to_string).collect::<Vec<_>>();if v.is_empty(){"无".into()}else{v.join(",")}}).unwrap_or_else(||"—".into());let actual=if rows.iter().skip(i+1).any(|r|r.race.contains(&p.t)){"比赛（赛历确认）"}else{"未验证"};txt.push_str(&format!("T{:02} | AI首选={} | 实际={} | Pt余额={} | Pt净变化={} | 新学技能ID={} | 回合运气={} | 累计运气={}\n",p.t,p.act,actual,p.pt.map(|v|v.to_string()).unwrap_or_else(||"—".into()),diff,skills,score(n.and_then(|n|n.l)),score(n.and_then(|n|n.sum))));}
 let tmp=f.with_extension("tmp");if let Err(err)=fs::write(&tmp,txt).and_then(|_|fs::rename(&tmp,f)){unsafe{ura_log(2,&format!("turn journal write: {err}"))};path=None;}
 }
}
'''
p.write_text(s)
print('ci_turn_journal: 应用完成')