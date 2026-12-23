"""SDK preparation adapter: independently recompute golden ingest with repository reference model.
Not the real ingestion service and not gate G-27.
"""
import json
import sys
from datetime import timezone
from pathlib import Path
root = Path(__file__).resolve().parents[3] / 'docs/contracts/fixtures'
sys.path.insert(0, str(root))
from checks.refingest import Ingestion, SINGLE_STATUS
from checks.privacy_rules import business_key_codes
output = []
for path in sorted((root / 'golden').glob('*.json')):
    top = json.loads(path.read_text())
    for case in [top, *top.get('additional_projects', [])]:
        if 'project' not in case or 'ingest' not in case.get('expected', {}):
            continue
        model = Ingestion(case)
        for item in sorted(case['inputs'], key=lambda item: item['seq']):
            decisions = model.submit(item)
            results = []
            for decision in decisions:
                result = {'index': decision.index, 'event_id': decision.event_id, 'status': decision.status}
                if decision.code:
                    result['code'] = decision.code
                if item['source_class'] == 'trusted_server' and decision.status in ('accepted', 'duplicate'):
                    result['accepted_at'] = decision.accepted_at.astimezone(timezone.utc).isoformat().replace('+00:00', 'Z')
                if decision.original_event_id:
                    result['original_event_id'] = decision.original_event_id
                results.append(result)
            status = 202 if 'events' in item['body'] else SINGLE_STATUS[decisions[0].status]
            normalized = {'seq': item['seq'], 'http_status': status, 'results': results}
            if status >= 400:
                normalized['error_code'] = decisions[0].code
            output.append({'case': f'{path.name}#{case["case"]}', 'project_id': case['project']['project_id'], 'input': item, 'actual': normalized,
                           'expected': next(result for result in case['expected']['ingest'] if result['seq'] == item['seq'])})
print(json.dumps(output, ensure_ascii=False))
