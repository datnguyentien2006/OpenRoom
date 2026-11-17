import json
import sys

for f in sys.argv[1:]:
    r = json.load(open('/home/usertiendat/s5-runs/%s.json' % f))
    a = r['sfu_after']
    print(f, 'subs_over_budget', a.get('subs_over_budget'), 'budget_kbps', a.get('budget_kbps'),
          'switches', a.get('switches_total'), 'degrade', a.get('degrade_transitions'),
          'promotions', a.get('promotions'), 'demotions', a.get('demotions'))
    subs = a.get('per_sub') or []
    if subs:
        print('   per-sub budget_kbps', sorted({s.get('budget_bps', 0) // 1000 for s in subs}),
              'promotions', sorted({s.get('promotions', 0) for s in subs}),
              'demotions', sorted({s.get('demotions', 0) for s in subs}))