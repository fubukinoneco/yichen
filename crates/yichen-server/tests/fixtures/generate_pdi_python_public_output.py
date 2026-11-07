"""Generate the Rust golden with the original typed Python PDI output adapter."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sys

REPOSITORY = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(REPOSITORY))

from core.beichen_hub.connectors.framework import FrameworkConnector, FrameworkPdiMessage, FrameworkSettings
from core.beichen_hub.contracts import HubResponse, HubResponseKind, ResponseTextItem, StandardOutputAction
from core.beichen_hub.framework_pdi import PDI_ROUTE, digest, publication_for, route_for, session_for

GOLDEN = Path(__file__).with_name('pdi_python_public_output_v1.json')


def build_fixture() -> dict:
    message = FrameworkPdiMessage(
        route_version=PDI_ROUTE, workspace_id='a' * 32, host_device_id='b' * 32,
        source_workspace_id='a' * 32, source_device_id='b' * 32,
        account_id='c' * 64, account_name='Synthetic Human', actor_kind='user',
        conversation_id='e' * 32, conversation_kind='direct', event_id='d' * 32,
        text='Synthetic Python typed input', timestamp_ms=1792222310686,
    )
    connector = FrameworkConnector()
    information = connector.information(message, display_name='Synthetic AI',
                                        settings=FrameworkSettings(join_connected_servers=True))
    route = route_for(message)
    source_key = digest([PDI_ROUTE, message.workspace_id, message.host_device_id,
                         message.source_workspace_id, message.source_device_id, message.event_id])
    information = information.model_copy(update={
        'source': information.source.model_copy(update={'external_event_id': 'pdi-desktop:' + source_key}),
        'routing_policy': information.routing_policy.model_copy(update={'session_id': session_for(route)}),
    })
    event = connector.bridge.to_inbound_event(information)
    event = event.model_copy(update={
        'event_id': 'evt_' + 'f' * 32,
        'metadata': {**event.metadata, 'pdi_route': route},
        'reply_target': event.reply_target.model_copy(update={
            'metadata': {**event.reply_target.metadata, 'pdi_route': route},
        }),
    })
    text = 'Synthetic AI response'
    response = HubResponse(response_id='resp_' + '0' * 32, run_id='run_' + '1' * 32,
                           inbound_event_id=event.event_id, sequence=1, kind=HubResponseKind.FINAL,
                           reply_target=event.reply_target, items=[ResponseTextItem(text=text)],
                           created_at=datetime(2026, 10, 17, 7, 31, 57, tzinfo=timezone.utc))
    _, publication = publication_for(connector, response, event)
    typed = StandardOutputAction.model_validate(publication['output'])
    assert typed.model_dump(mode='json') == publication['output']
    assert publication['output_sha256'] == digest(publication['output'])
    return {'generator': 'generate_pdi_python_public_output.py: original FrameworkConnector/HubResponse/publication_for/StandardOutputAction.model_dump',
            'host': {'person_id': 'a' * 64, 'device_id': message.host_device_id, 'workspace_id': message.workspace_id},
            'event_account': message.account_id, 'conversation_kind': message.conversation_kind,
            'expected_text': text, 'publication': publication}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument('--write', action='store_true')
    args = parser.parse_args()
    fixture = build_fixture()
    if args.write:
        GOLDEN.write_text(json.dumps(fixture, ensure_ascii=True, sort_keys=True, indent=2) + '\n', encoding='utf-8')
        print('Generated original typed PDI public-output golden')
    else:
        assert json.loads(GOLDEN.read_text(encoding='utf-8')) == fixture, 'Regenerate the typed golden after a real contract change'
        print('Original typed PDI public-output golden matches current Python contracts')


if __name__ == '__main__':
    main()
