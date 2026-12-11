import json, sys
R = sys.argv[1]
pol = ['conservative','widening','all_variant','descriptor_only','descriptor_real','descriptor_oracle']
for c in ['base','arb','bsc','eth']:
    a = json.load(open(f'{R}/arrival_replay_{c}10k.json'))
    T = a['totals']; ph = a['per_hash_singletons_and_g1']
    u = lambda t: ph + t['first_member_naive'] + t['rejected'] + t['jump_fallback'] + t['family_compiles']
    batch = u(T['descriptor_oracle']); naive = ph + a['family_members']
    print(c, 'bytecodes', a['bytecodes'], 'naive', naive, 'batch', batch, 'families', a['families'], 'members', a['family_members'], 'per_hash', ph)
    print('   ', ' '.join(f"{p}={u(T[p])}({(u(T[p])/batch-1)*100:+.1f}%)" for p in pol))
    print('    batch vs naive %.1f%%, descriptor_real vs naive %.1f%%' % ((batch/naive-1)*100, (u(T['descriptor_real'])/naive-1)*100))
    cov = json.load(open(f'{R}/descriptor_coverage_{c}10k.json'))['families']
    zero = [r for r in cov if r['hindsight_variants'] == 0]
    solc = [r for r in cov if r['hindsight_variants'] > 0 and r['verified'] and r['solc_covered'] == r['hindsight_variants']]
    clone = [r for r in cov if r['eip1167'] and r['hindsight_variants'] > 0 and r not in solc]
    fm = len(cov); mm = sum(r['size'] for r in cov)
    def pc(x):
        s = sum(r['size'] for r in x)
        return f"{len(x)}/{fm}={len(x)/fm*100:.1f}% fam, {s}/{mm}={s/mm*100:.1f}% mem"
    print('    zero-variant', pc(zero)); print('    solc full   ', pc(solc)); print('    clone       ', pc(clone)); print('    total       ', pc(zero + solc + clone))
    ver = [r for r in cov if r['verified']]
    cv = sum(r['solc_covered'] for r in ver); hv = sum(r['hindsight_variants'] for r in ver)
    print('    verified %d/%d; variant positions covered %d/%d = %.1f%%' % (len(ver), fm, cv, hv, 100*cv/hv))
    print('    widening recompiles hist', a['widening_recompile_histogram'], '; table positions desc_real', T['descriptor_real']['table_positions'], 'hindsight', a['hindsight_variant_positions'])
