#!/usr/bin/env python3
"""Build relocatable native basic blocks from reviewed, verified opcode shapes.

Inputs contain opcode structure and numeric constants only, never SWF resources.
All reads are materialized in instruction order. Runtime classes, scripts,
slots, callees and multinames come from the current method's verified code.
"""
from pathlib import Path
import re
import sys
sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parent
BASIC_METHOD_COUNT = 4
METHODS = [('Distance', 6), ('Support', 3), ('ProcessTwo', 5), ('ProcessThree', 5), ('SynchronizeTransform', 0), ('MatrixSet', 1), ('SweepTransform', 2), ('DistancePC', 6), ('TimeOfImpact', 4), ('Velocity', 0), ('Position', 1), ('BroadQuery', 7), ('BinarySearch', 3), ('Overlap', 1), ('MoveProxy', 2), ('Island', 4), ('World', 1)]

def parse(line):
    if line.startswith('LookupSwitch('):
        return 'LookupSwitch', {'offsets': re.findall(r'value: (\d+)',line)}
    kind=line.split(' ',1)[0]
    if ' {' not in line:return kind,{}
    body=line[len(kind)+2:].strip()[1:-1]
    # Use the outer braces directly; nested payloads are opaque.
    body=line[line.index('{')+1:line.rindex('}')]
    chunks=[];start=0;depth=0;quote=False;escape=False
    for i,c in enumerate(body):
        if quote:
            if escape:escape=False
            elif c=='\\':escape=True
            elif c=='"':quote=False
            continue
        if c=='"':quote=True
        elif c in '{([':depth+=1
        elif c in '})]':depth-=1
        elif c==',' and depth==0:chunks.append(body[start:i]);start=i+1
    chunks.append(body[start:])
    return kind,dict(x.strip().split(': ',1) for x in chunks if x.strip())

def effect(k,f):
    if k.startswith('Push') and k not in ['PushScope']:return 0,1
    if k in ['GetLocal','GetScriptGlobals','GetScopeObject','GetOuterScope']:return 0,1
    if k in ['GetSlot','Coerce','Negate','StoreLocal','CoerceI','CoerceU','CoerceA','Not','BitNot','Increment','Decrement','IncrementI','DecrementI']:return 1,1
    if k in ['SetLocal','Pop','PushScope','ReturnValue','LookupSwitch','IfTrue','IfFalse']:return 1,0
    if k in ['Jump','Kill','IncLocalI','ReturnVoid']:return 0,0
    if k=='Dup':return 1,2
    if k=='Swap':return 2,2
    if k.startswith('If') and k.endswith('Numeric'):return 2,0
    if k.endswith('Numeric') or k in ['Add','Subtract','Multiply','Divide','Equals','LessThan','LessEquals','GreaterThan','GreaterEquals','GetPropertyFast','BitAnd','BitOr','BitXor','AsTypeLate','CoerceISwapPop','CoerceUSwapPop']:return 2,1
    if k in ['SetSlotNoCoerce','SetSlot']:return 2,0
    if k in ['CallMethod','CallNative']:return int(f['num_args'])+1,int(f['push_return_value']=='true')
    if k=='CallProperty' or k=='ConstructSlot':return int(f['num_args'])+1,1
    if k=='SetPropertyFast':return 3,0
    raise ValueError(k)

def targets(ops,i):
    k,f=ops[i]
    if k.startswith('Return'):return []
    if k=='LookupSwitch':return list(map(int,f['offsets']))
    if k=='Jump':return [int(f['offset'])]
    if k.startswith('If'):return [int(f['offset']),i+1]
    return [i+1] if i+1<len(ops) else []

def compile_method(name,params):
    lines=(ROOT/'templates'/f'{name}.ir').read_text().splitlines()
    ops=list(map(parse,lines));patterns=[];guards=[];bindings=[];maxlocal=params
    for i,(k,f) in enumerate(ops):
        if k=='LookupSwitch':
            patterns.append(f'Op::LookupSwitch(s{i})')
            guards.extend([f's{i}.default_offset.get() == {f["offsets"][0]}',f's{i}.case_offsets.len() == {len(f["offsets"])-1}'])
            guards.extend(f's{i}.case_offsets[{j}].get() == {v}' for j,v in enumerate(f['offsets'][1:]))
            continue
        fields=[]
        for field,value in f.items():
            if field=='index' and k in ['GetLocal','SetLocal','StoreLocal','Kill','IncLocalI']:
                fields.append(f'{field}: l{i}');bindings.append(f'({value}, *l{i})');maxlocal=max(maxlocal,int(value))
            elif field=='value' and k=='PushDouble':
                fields.append(f'value: n{i}')
                literal='f64::NAN' if value=='NaN' else value+'_f64'
                guards.append(f'n{i}.to_bits() == ({literal}).to_bits()')
            elif field in ['multiname','class','script','method','return_type']:
                if field=='multiname':
                    fields.append(f'{field}: m{i}')
                    guards.append(f'!m{i}.has_lazy_component()' if k=='CallProperty' else f'm{i}.has_lazy_name() && !m{i}.has_lazy_ns()')
                else:fields.append(f'{field}: _')
            elif field=='index' and k in ['GetSlot','SetSlot','SetSlotNoCoerce','CallMethod','ConstructSlot']:
                fields.append(f'{field}: _')
            else:fields.append(f'{field}: {value}')
        patterns.append('Op::'+k+(' { '+', '.join(fields)+' }' if fields else ''))
    recognizer=f'''if let [{', '.join(patterns)}] = code {{
        if {' && '.join(guards) or 'true'} {{
            return Plan::bind(Kind::{name}, {params}, {maxlocal+1}, num_locals, &[{', '.join(bindings)}]);
        }}
    }}'''
    depths={0:0};work=[0]
    while work:
        i=work.pop();a,b=effect(*ops[i]);assert depths[i]>=a,(i,ops[i],depths[i]);out=depths[i]-a+b
        for t in targets(ops,i):
            assert 0<=t<len(ops),(i,t)
            if t in depths:assert depths[t]==out,(i,t,depths[t],out)
            else:depths[t]=out;work.append(t)
    starts={0}
    for i,(k,f) in enumerate(ops):
        if k.startswith(('If','Return')) or k in ['Jump','LookupSwitch']:
            starts.update(targets(ops,i))
            if i+1<len(ops):starts.add(i+1)
    starts=sorted(starts);body=[f'pub(super) fn native_{name.lower()}(&mut self, plan: &Plan, code: &[Op<\'gc>]) -> Result<Value<\'gc>, Error<\'gc>> {{',f'let mut r: [Value<\'gc>; {maxlocal+1}] = std::array::from_fn(|i| plan.local(self, i));',f'#[allow(unused_mut, unused_variables)] let mut edge = [Value::Undefined; {max(depths.values())}];','#[allow(unused_mut)] let mut pc = 0;', 'loop { match pc {']
    for n,start in enumerate(starts):
        if start not in depths:continue
        end=starts[n+1] if n+1<len(starts) else len(ops);stack=[f'edge[{j}]' for j in range(depths[start])];terminated=False
        body.append(f'{start} => {{')
        def emit(s):body.append(s)
        def pop():return stack.pop()
        def push(expr,i):emit(f'let v{i} = {expr};');stack.append(f'v{i}')
        def save():
            if stack:
                emit(f'let outgoing = [{", ".join(stack)}];')
                emit(f'edge[..{len(stack)}].copy_from_slice(&outgoing);')
        for i in range(start,end):
            k,f=ops[i]
            if k=='GetLocal':push(f'r[{f["index"]}]',i)
            elif k=='SetLocal':emit(f'r[{f["index"]}] = {pop()};')
            elif k=='StoreLocal':emit(f'r[{f["index"]}] = {stack[-1]};')
            elif k=='Kill':emit(f'r[{f["index"]}] = Value::Undefined;')
            elif k=='GetScopeObject':emit(f'self.op_get_scope_object({f["index"]})?;');push('self.pop_stack()',i)
            elif k=='GetOuterScope':emit(f'self.op_get_outer_scope({f["index"]})?;');push('self.pop_stack()',i)
            elif k=='CoerceA':pass
            elif k in ['CoerceISwapPop','CoerceUSwapPop']:
                v=pop();emit(f'let _ = {pop()};');push(f'self.nm_coerce_{"i" if k=="CoerceISwapPop" else "u"}({v})?',i)
            elif k in ['IncrementI','DecrementI','Increment','Decrement','CoerceI','CoerceU','Not','BitNot']:
                handler=re.sub(r'(?<!^)([A-Z])',r'_\1',k).lower();push(f'self.nm_{handler}({pop()})?',i)
            elif k in ['BitAnd','BitOr','AsTypeLate','Equals','LessEquals']:
                b=pop();a=pop();handler=re.sub(r'(?<!^)([A-Z])',r'_\1',k).lower();push(f'self.nm_{handler}({a}, {b})?',i)
            elif k=='SetPropertyFast':
                v=pop();key=pop();o=pop();emit(f'self.nm_set_index(code, {i}, {o}, {key}, {v})?;')
            elif k=='ConstructSlot':
                args=[pop() for _ in range(int(f['num_args']))][::-1];o=pop();push(f'self.nm_construct(code, {i}, {o}, &[{", ".join(args)}])?',i)
            elif k=='PushScope':emit(f'self.push_stack({pop()}); self.op_push_scope()?;')
            elif k in ['PushTrue','PushFalse']:push(f'Value::Bool({str(k=="PushTrue").lower()})',i)
            elif k=='PushNull':push('Value::Null',i)
            elif k=='PushShort':push(f'Value::Integer({f["value"]})',i)
            elif k=='PushDouble':push('Value::Number(f64::NAN)' if f['value']=='NaN' else f'Value::Number({f["value"]})',i)
            elif k=='Dup':stack.append(stack[-1])
            elif k=='Pop':emit(f'let _ = {pop()};')
            elif k=='Swap':stack[-1],stack[-2]=stack[-2],stack[-1]
            elif k=='GetSlot':push(f'self.nm_get(code, {i}, {pop()})?',i)
            elif k in ['SetSlot','SetSlotNoCoerce']:
                v=pop();o=pop();emit(f'self.nm_set(code, {i}, {o}, {v})?;')
            elif k=='GetScriptGlobals':emit(f'let Op::GetScriptGlobals {{ script }} = code[{i}] else {{ unreachable!() }};');push('Value::from(script.globals(self.context)?)',i)
            elif k=='GetPropertyFast':v=pop();o=pop();push(f'self.nm_index(code, {i}, {o}, {v})?',i)
            elif k=='Coerce':push(f'self.nm_coerce(code, {i}, {pop()})?',i)
            elif k=='Negate':push(f'Value::Number(-{pop()}.coerce_to_number(self)?)',i)
            elif k=='IncLocalI':emit(f'r[{f["index"]}] = r[{f["index"]}].coerce_to_i32(self)?.wrapping_add(1).into();')
            elif k in ['Add','Subtract','Multiply','Divide']:
                b=pop();a=pop();push(f'self.aot_{k.lower()}({a}, {b})?',i)
            elif k.endswith('Numeric') and not k.startswith('If'):
                b=pop();a=pop();operator={'AddNumeric':'+','SubtractNumeric':'-','MultiplyNumeric':'*','DivideNumeric':'/','EqualsNumeric':'==','LessThanNumeric':'<','LessEqualsNumeric':'<=','GreaterThanNumeric':'>','GreaterEqualsNumeric':'>='}[k]
                if k in ['AddNumeric','SubtractNumeric','MultiplyNumeric','DivideNumeric']:push(f'self.aot_{k[:-7].lower()}({a}, {b})?',i)
                else:push(f'Value::Bool({a}.as_f64() {operator} {b}.as_f64())',i)
            elif k in ['CallMethod','CallNative','CallProperty']:
                args=[pop() for _ in range(int(f['num_args']))][::-1];o=pop();expr=f'self.nm_call(code, {i}, {o}, &[{", ".join(args)}])?'
                if k=='CallProperty' or f['push_return_value']=='true':push(expr,i)
                else:emit(expr+';')
            elif k.startswith('If'):
                emit('self.timeout_check()?;')
                if k in ['IfTrue','IfFalse']:condition=f'{pop()}.coerce_to_boolean()';yes=k=='IfTrue'
                else:
                    b=pop();a=pop();operator={'IfEqualsNumeric':'==','IfLessThanNumeric':'<','IfLessEqualsNumeric':'<=','IfGreaterThanNumeric':'>','IfGreaterEqualsNumeric':'>='}[k]
                    condition=f'({a}.as_f64() {operator} {b}.as_f64())';yes=f['jump_if_true']=='true'
                save();emit(f'pc = if {condition} == {str(yes).lower()} {{ {f["offset"]} }} else {{ {i+1} }};');terminated=True
            elif k=='Jump':emit('self.timeout_check()?;');save();emit(f'pc = {f["offset"]};');terminated=True
            elif k=='LookupSwitch':emit('self.timeout_check()?;');emit(f'self.push_stack({pop()});');emit(f'let Op::LookupSwitch(switch) = &code[{i}] else {{ unreachable!() }};');save();emit('pc = self.lookup_switch(switch);');terminated=True
            elif k=='ReturnValue':emit(f'self.push_stack({pop()});');emit(f'let Op::ReturnValue {{ return_type }} = code[{i}] else {{ unreachable!() }};');emit('return self.return_value(return_type);');terminated=True
            elif k=='ReturnVoid':emit(f'let Op::ReturnVoid {{ return_type }} = code[{i}] else {{ unreachable!() }};');emit('return Ok(self.return_void(return_type));');terminated=True
            else:raise ValueError((name,i,k))
        if not terminated:save();emit(f'pc = {end};')
        emit('}')
    body+=['_ => unreachable!("verified native block"),','}}}']
    return recognizer,'\n'.join(body)

if __name__=='__main__':
    recognizers=[];bodies=[]
    for name,params in METHODS:
        r,b=compile_method(name,params);recognizers.append(r);bodies.append(b)
    basic, extended = recognizers[:BASIC_METHOD_COUNT], recognizers[BASIC_METHOD_COUNT:]
    (ROOT/'shapes.rs').write_text(
        "// Generated by generate.py; do not edit.\nuse super::*;\n"
        "pub(super) fn recognize(code: &[Op<'_>], num_locals: u32, extended: bool) -> Option<Plan> {\n"
        + '\n'.join(basic)
        + "\nif !extended { return None; }\n"
        + '\n'.join(extended)
        + "\nNone\n}\n"
    )
    (ROOT.parent/'activation/native_methods/generated.rs').write_text('// Generated by native_methods/generate.py; do not edit.\nuse super::*;\nimpl<\'a, \'gc> Activation<\'a, \'gc> {\n'+'\n'.join(bodies)+'\n}\n')

    from support_layout_gen import generate_support_layout
    generate_support_layout(ROOT, parse)
    import subprocess
    subprocess.run(["rustfmt", "--edition", "2024", str(ROOT/"shapes.rs"), str(ROOT/"support_layout.rs"), str(ROOT.parent/"activation/native_methods/generated.rs")], check=True)
