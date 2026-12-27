import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { click, flush, installDom } from './dom-stub.mjs';
import { createAutoPresets, PRESET_STORAGE_KEY, PRESET_COUNT } from '../../../crates/bypass-gui/frontend/presets.js';
import { createCalibrationStore, DEFAULT_AUTO_PARAMS, DEFAULT_SENSORS } from '../../../crates/bypass-gui/frontend/calibration.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { createDisplayPrefs } from '../../../crates/bypass-gui/frontend/prefs.js';
import { createTauriBridge, EXIT_REQUESTED_EVENT, TICK_EVENT } from '../../../crates/bypass-gui/frontend/bridge.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { makeTick } from '../fixture.js';
import { h, scrollInWorkarea } from '../../../crates/bypass-gui/frontend/views/dom.js';

let env;
beforeEach(() => { env=installDom(); });
afterEach(() => { env.restore(); });
const tuned={...DEFAULT_AUTO_PARAMS,approach_target_c:7,fan_kp:7.5};
function memory(raw=null) {
  const values=new Map(raw===null?[]:[[PRESET_STORAGE_KEY,raw]]);
  return {getItem:key=>values.get(key)??null,setItem:(key,value)=>values.set(key,value)};
}
function snapshot(params=DEFAULT_AUTO_PARAMS,sensors=DEFAULT_SENSORS) {
  return {params:{...params},sensors:{...sensors},revision:0,valid:true,notice:null};
}
function mount({invoke=null,active=false}={}) {
  const calls=[];
  const target=memory();
  const presets=createAutoPresets({storage:target});
  presets.save(0,'安静',tuned);
  const calibration=createCalibrationStore({initial:snapshot(DEFAULT_AUTO_PARAMS,{...DEFAULT_SENSORS,t_in_offset_c:0.5,flow_k_ppl:460}),invoke:async(name,args)=>{
    calls.push({name,args});
    if(invoke)return invoke(name,args);
    return {ok:true,value:{params:args.params,sensors:args.calibration,revision:calibration.get().revision+1,valid:true,notice:null,active}};
  }});
  calibration.setAutoActive(active);
  const shell=createShell({presets,calibration,prefs:createDisplayPrefs({storage:null}),onOpenDrawer() {}});
  const tick=makeTick({authority:{armed:true}});
  shell.update(buildRunModel(tick,{history:[tick]}));
  return {shell,presets,calibration,calls,target};
}
function type(input,value) {input.value=String(value);input.dispatchEvent({type:'input'});}
function select(shell,value) {const el=shell.el.querySelector('#shell-preset');el.value=value;el.dispatchEvent({type:'change'});return el;}
function chooseSlot(shell,index) {const input=shell.el.querySelector(`#preset-slot-${index}`);input.checked=true;input.dispatchEvent({type:'change'});return input;}

test('four presets round-trip with independent copies and no sensors or lifecycle fields',()=>{
  const target=memory(),presets=createAutoPresets({storage:target});
  assert.equal(presets.get().length,PRESET_COUNT);
  const params={...tuned,armed:true,sensors:DEFAULT_SENSORS,active:true};
  assert.equal(presets.save(2,'  安静  ',params).ok,true);
  params.fan_kp=99;
  const slots=presets.get();slots[2].params.fan_kp=1;
  const reloaded=createAutoPresets({storage:target});
  assert.equal(reloaded.get()[2].name,'安静');
  assert.deepEqual(reloaded.get()[2].params,tuned);
  assert.deepEqual(Object.keys(JSON.parse(target.getItem(PRESET_STORAGE_KEY))),['version','slots']);
  assert.equal(reloaded.match(tuned),2);
  assert.equal(reloaded.match(DEFAULT_AUTO_PARAMS),-1);
});

test('invalid slots are isolated; bad, future-version and unavailable stores start empty',()=>{
  const slot={name:'有效',params:tuned};
  const raw=JSON.stringify({version:1,slots:[slot,{name:'坏值',params:{...tuned,pump_min_pct:999}},null,slot,slot]});
  const presets=createAutoPresets({storage:memory(raw)});
  assert.equal(presets.get().length,4);
  assert.equal(presets.get()[0].name,'有效');
  assert.equal(presets.get()[1],null);
  assert.equal(presets.get()[3].name,'有效');
  for(const raw of ['{','null','[]',JSON.stringify({version:2,slots:[slot]})]) {
    assert.deepEqual(createAutoPresets({storage:memory(raw)}).get(),[null,null,null,null]);
  }
  assert.deepEqual(createAutoPresets({storage:{getItem(){throw Error('blocked');}}}).get(),[null,null,null,null]);
});

test('storage failure does not claim success, replace the slot or notify subscribers',()=>{
  const target=memory(),presets=createAutoPresets({storage:target});
  presets.save(0,'原值',DEFAULT_AUTO_PARAMS);
  let notices=0;presets.subscribe(()=>notices++);
  target.setItem=()=>{throw Error('quota');};
  assert.deepEqual(presets.save(0,'新值',tuned),{ok:false,error:'storage'});
  assert.equal(presets.get()[0].name,'原值');
  assert.equal(notices,0);
  assert.equal(presets.save(-1,'测试',tuned).ok,false);
  assert.equal(presets.save(0,'测试',{...tuned,fan_kp:500}).ok,false);
});

test('slot Save is local; Load changes only parameter draft and preserves sensor edits',async()=>{
  const {shell,presets,calls,calibration}=mount();
  try {
    shell.setActive('settings');
    type(shell.el.querySelector('#cal-fan-kp'),8);
    type(shell.el.querySelector('#cal-t-in-offset-c'),1.2);
    chooseSlot(shell,1);
    type(shell.el.querySelector('#preset-name'),'夏季');
    click(shell.el.querySelector('#preset-save'));
    assert.equal(presets.get()[1].params.fan_kp,8);
    chooseSlot(shell,0);
    click(shell.el.querySelector('#preset-load'));
    assert.equal(shell.el.querySelector('#cal-fan-kp').value,'7.5');
    assert.equal(shell.el.querySelector('#cal-t-in-offset-c').value,'1.2');
    assert.equal(calibration.get().params.fan_kp,5);
    assert.deepEqual(calls,[]);
    assert.match(shell.el.querySelector('.preset-result').textContent,/应用并保存/);
  } finally {shell.destroy();}
});

test('one shared pair of buttons follows the radio selection; choosing never loads or saves',()=>{
  const {shell,presets,calls}=mount();
  try {
    shell.setActive('settings');
    const panel=shell.el.querySelector('#settings-auto-presets');
    assert.equal(panel.querySelectorAll('button').length,2);
    assert.equal(panel.querySelectorAll('input[type="radio"]').length,4);
    assert.equal(shell.el.querySelector('#preset-name').value,'安静');
    type(shell.el.querySelector('#cal-fan-kp'),9);
    chooseSlot(shell,3);
    assert.equal(shell.el.querySelector('#preset-slot-0').checked,false);
    assert.equal(shell.el.querySelector('#preset-slot-3').checked,true);
    assert.equal(shell.el.querySelector('#preset-load').disabled,true);
    assert.equal(shell.el.querySelector('#preset-save').disabled,false);
    assert.equal(shell.el.querySelector('#preset-name').value,'');
    assert.equal(shell.el.querySelector('#cal-fan-kp').value,'9');
    assert.equal(presets.get()[3],null);
    type(shell.el.querySelector('#preset-name'),'未保存名称');
    chooseSlot(shell,0);
    chooseSlot(shell,3);
    assert.equal(shell.el.querySelector('#preset-name').value,'未保存名称');
    assert.deepEqual(calls,[]);
  } finally {shell.destroy();}
});

test('shared slot actions retain edits on storage failure and follow the apply lock',async()=>{
  let finish;
  const {shell,presets,target}=mount({invoke:()=>new Promise(resolve=>{finish=resolve;})});
  try {
    target.setItem=()=>{throw Error('quota');};
    chooseSlot(shell,2);
    type(shell.el.querySelector('#preset-name'),'保留名称');
    click(shell.el.querySelector('#preset-save'));
    assert.equal(presets.get()[2],null);
    assert.equal(shell.el.querySelector('#preset-name').value,'保留名称');
    assert.match(shell.el.querySelector('.preset-result').textContent,/未保存/);
    select(shell,'0');
    for(const id of ['preset-slot-0','preset-slot-2','preset-name','preset-save','preset-load']) {
      assert.equal(shell.el.querySelector(`#${id}`).disabled,true);
    }
    finish({ok:false,error:'refused'});await flush();
    assert.equal(shell.el.querySelector('#preset-slot-2').checked,true);
    assert.equal(shell.el.querySelector('#preset-name').disabled,false);
    assert.equal(shell.el.querySelector('#preset-name').value,'保留名称');
  } finally {shell.destroy();}
});

test('section navigation changes only the workarea scroll position',()=>{
  const target=h('section'),work=h('main',{class:'workarea'},[target]),body=h('div',{},[work]);
  body.scrollTop=0;work.scrollTop=100;
  work.getBoundingClientRect=()=>({top:80});
  target.getBoundingClientRect=()=>({top:420});
  target.scrollIntoView=()=>{throw Error('must not scroll ancestors');};
  scrollInWorkarea(target);
  assert.equal(work.scrollTop,440);
  assert.equal(body.scrollTop,0);
});

test('header switching uses one approved save and preserves auto state, sensors and manual intent',async()=>{
  for(const active of [false,true]) {
    const {shell,calibration,calls}=mount({active});
    try {
      const duty=shell.el.querySelector('#control-duty-a');type(duty,42);
      const sensors=calibration.get().sensors;
      const picker=select(shell,'0');
      assert.equal(picker.disabled,true);
      assert.equal(shell.el.querySelector('#cal-fan-kp').disabled,true);
      await flush();
      assert.equal(calls.length,1);
      assert.equal(calls[0].name,'set_host_auto');
      assert.equal(calls[0].args.active,undefined);
      assert.deepEqual(calls[0].args.params,tuned);
      assert.deepEqual(calls[0].args.calibration,sensors);
      assert.equal(calibration.get().autoActive,active);
      assert.equal(duty.value,'42');
      assert.equal(picker.value,'0');
      assert.equal(picker.disabled,false);
    } finally {shell.destroy();}
  }
});

test('unapplied calibration blocks a header switch without overwriting edits or sending',async()=>{
  const {shell,calls}=mount();
  try {
    type(shell.el.querySelector('#cal-fan-kp'),9);
    select(shell,'0');await flush();
    assert.equal(shell.el.querySelector('#cal-fan-kp').value,'9');
    assert.match(shell.el.querySelector('.notice-bar-text').textContent,/未应用/);
    assert.equal(shell.el.querySelector('#shell-preset').value,'');
    assert.deepEqual(calls,[]);
  } finally {shell.destroy();}
});

test('equivalent presets keep the explicitly selected slot instead of jumping to the first match',async()=>{
  const {shell,presets,calls}=mount();
  try {
    presets.save(1,'同参数另一槽位',tuned);
    select(shell,'1');await flush();
    assert.equal(calls.length,1);
    assert.equal(shell.el.querySelector('#shell-preset').value,'1');
    presets.save(1,'重命名后',tuned);
    assert.equal(shell.el.querySelector('#shell-preset').value,'1');
  } finally {shell.destroy();}
});

test('empty slot sends nothing and Manage focuses the preset manager',async()=>{
  const {shell,calls}=mount();
  try {
    select(shell,'3');await flush();
    assert.deepEqual(calls,[]);
    select(shell,'manage');
    assert.equal(shell.getActive(),'settings');
    assert.equal(env.doc.activeElement.id,'settings-auto-presets');
    assert.equal(shell.el.querySelector('#shell-theme'),null);
  } finally {shell.destroy();}
});

test('saved presets cannot overwrite sensors before authoritative calibration loads',async()=>{
  const presets=createAutoPresets({storage:memory()});presets.save(0,'预设',tuned);
  const calls=[];
  const calibration=createCalibrationStore({invoke:async(name,args)=>{calls.push({name,args});return {ok:true,value:{...snapshot(args.params,args.calibration),active:false}};}});
  const shell=createShell({calibration,presets,prefs:createDisplayPrefs({storage:null}),onOpenDrawer(){}});
  try {
    select(shell,'0');await flush();
    assert.deepEqual(calls,[]);
    assert.match(shell.el.querySelector('.notice-bar-text').textContent,/尚未从后端/);
    // Even an identical factory readback must unlock the existing options.
    calibration.adoptSnapshot(snapshot());
    assert.equal(shell.el.querySelector('#shell-preset option[value="0"]').disabled,false);
    calibration.adoptSnapshot({...snapshot(DEFAULT_AUTO_PARAMS,{...DEFAULT_SENSORS,t_in_offset_c:1.2}),revision:1});
    select(shell,'0');await flush();
    assert.equal(calls.length,1);
    assert.equal(calls[0].args.calibration.t_in_offset_c,1.2);
  } finally {shell.destroy();}
});

test('pending switches cannot double-submit and failures release controls without false success',async()=>{
  let finish;
  const {shell,calls,calibration}=mount({invoke:()=>new Promise(resolve=>{finish=resolve;})});
  try {
    select(shell,'0');select(shell,'0');
    assert.equal(calls.length,1);
    finish({ok:false,error:'保存被拒绝'});await flush();
    assert.equal(calibration.get().params.fan_kp,5);
    assert.equal(shell.el.querySelector('#shell-preset').value,'');
    assert.equal(shell.el.querySelector('#shell-preset').disabled,false);
    assert.match(shell.el.querySelector('.notice-bar-text').textContent,/保存被拒绝/);
  } finally {shell.destroy();}
});

test('a thrown bridge failure is shown and does not strand a busy preset or form',async()=>{
  const {shell}=mount({invoke:async()=>{throw Error('transport gone');}});
  try {
    select(shell,'0');await flush();
    assert.equal(shell.el.querySelector('#shell-preset').disabled,false);
    assert.equal(shell.el.querySelector('#cal-fan-kp').disabled,false);
    assert.match(shell.el.querySelector('.notice-bar-text').textContent,/transport gone/);
  } finally {shell.destroy();}
});

test('tray exit is a UI event separate from the data tick and does not invoke device commands',async()=>{
  const handlers=new Map(),calls=[];
  const bridge=createTauriBridge({__TAURI__:{core:{invoke:async(...args)=>calls.push(args)},event:{listen:async(name,handler)=>{handlers.set(name,handler);return ()=>handlers.delete(name);}},window:{getCurrentWindow:()=>({destroy:async()=>calls.push('destroy')})}}});
  let ticks=0,exits=0;
  await bridge.subscribeTicks(()=>ticks++);
  const unlisten=await bridge.onExitRequested(()=>exits++);
  handlers.get(TICK_EVENT)({payload:{seq:1}});
  handlers.get(EXIT_REQUESTED_EVENT)({payload:null});
  assert.equal(ticks,1);assert.equal(exits,1);assert.deepEqual(calls,[]);
  unlisten();assert.equal(handlers.has(EXIT_REQUESTED_EVENT),false);
  assert.equal((await bridge.closeWindow()).ok,true);
  assert.deepEqual(calls,['destroy']);
});
