"""Generate role bindings for the reviewed, handwritten Support kernel."""
import hashlib

def generate_support_layout(root, parse):
    expected = "6a7601b6230c093f1dafd3f395d787d1e0270b7f8ebf38042d5ac1224eba21fc"
    actual = hashlib.sha256((root/'templates/Support.ir').read_bytes()).hexdigest()
    assert actual == expected, "Review the Support numerical kernel before changing its instruction template"
    ops=[parse(x) for x in (root/'templates/Support.ir').read_text().splitlines()]
    r={0:'shape',1:'transform',2:'number',3:'number'};stack=[];groups={};coerces=[]
    for i,(k,f) in enumerate(ops):
     if k=='GetLocal':stack.append(r.get(int(f['index']),'unknown'))
     elif k in ['SetLocal','StoreLocal']:
      r[int(f['index'])]=stack[-1]
      if k=='SetLocal':stack.pop()
     elif k=='GetSlot':
      role=stack.pop();slot=int(f['index']);groups.setdefault((role,slot),[]).append(i)
      stack.append({('shape',11):'vector',('shape',16):'array',('shape',17):'number',('transform',0):'vector',('transform',1):'matrix',('matrix',0):'vector',('matrix',1):'vector',('vector',0):'number',('vector',1):'number'}[(role,slot)])
     elif k=='GetPropertyFast':stack.pop();assert stack.pop()=='array';stack.append('vector')
     elif k=='Coerce':coerces.append(i)
     elif k.startswith('Push'):stack.append('number')
     elif k in ['MultiplyNumeric','AddNumeric']:stack.pop();stack.pop();stack.append('number')
     elif k.startswith('If'):stack.pop();stack.pop()
     elif k=='Dup':stack.append(stack[-1])
     elif k=='IncLocalI':r[int(f['index'])]='number'
     elif k=='SetSlotNoCoerce':
      assert stack.pop()=='number';role=stack.pop();groups.setdefault((role,int(f['index'])),[]).append(i)
     elif k=='ReturnValue':stack.pop()
     elif k=='Jump':pass
     else:raise ValueError((i,k))

    fields={('shape',11):'output',('shape',16):'vertices',('shape',17):'count',('transform',0):'position',('transform',1):'rotation',('matrix',0):'column0',('matrix',1):'column1',('vector',0):'x',('vector',1):'y'}
    s='// Generated from Support.ir; all physical slot ids are captured.\nuse super::*;\nimpl SupportLayout {\npub(super) fn bind(code: &[Op<\'_>]) -> Option<Self> {\n'
    for key,pcs in groups.items():
     name=fields[key]
     s+=f'let {name} = slot_id(code, {pcs[0]})?;\n'
     for pc in pcs[1:]:s+=f'if slot_id(code, {pc})? != {name} {{ return None; }}\n'
    s+=f'let Op::Coerce {{ class: vector_class }} = code[{coerces[0]}] else {{ return None }};\n'
    for pc in coerces[1:]:s+=f'if !matches!(code[{pc}], Op::Coerce {{ class }} if class == vector_class) {{ return None; }}\n'
    s+='Some(Self { '+', '.join(fields.values())+f', coerce_at: {coerces[0]} '+'})\n}}\n'
    (root/'support_layout.rs').write_text(s)
