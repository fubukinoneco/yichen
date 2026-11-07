"""Fixed renderer contracts, independent of any caller's AI workflow."""

from copy import deepcopy
from functools import lru_cache
import json
from pathlib import Path

DOCUMENT_TYPES = ('text_custom', 'reading', 'table')


def _object(properties, required=()):
    return {'type': 'object', 'properties': properties, 'required': list(required), 'additionalProperties': False}


def _array(items, maximum=4096):
    return {'type': 'array', 'items': items, 'minItems': 1, 'maxItems': maximum}


def document_data_schemas():
    """Plain source values and references only; layout cannot introduce content."""
    identifier = {'type': 'string', 'pattern': '^[A-Za-z][A-Za-z0-9_-]{0,79}$'}
    paragraph = _object({
        'id': identifier, 'text': {'type': 'string', 'minLength': 1, 'maxLength': 250000},
        'position': {'type': 'string', 'minLength': 1, 'maxLength': 80},
    }, ('id', 'text'))
    source = _object({
        'position_axis': {'enum': ['paragraph', 'media']}, 'paragraphs': _array(paragraph),
    }, ('paragraphs',))
    reference = _object({
        'paragraph_id': identifier,
        'start': {'type': 'integer', 'minimum': 0}, 'end': {'type': 'integer', 'minimum': 1},
    }, ('paragraph_id',))
    width = {'type': 'integer', 'minimum': 1280, 'maximum': 3200}
    layout = _object({
        'width': width, 'height': {'type': 'integer', 'minimum': 1, 'maximum': 12000},
        'font_size': {'type': 'integer', 'minimum': 22, 'maximum': 40},
        'line_height': {'type': 'number', 'minimum': 1.25, 'maximum': 1.8},
        'paragraph_gap': {'type': 'integer', 'minimum': 8, 'maximum': 40},
        'alignment': {'enum': ['left', 'center']}, 'accent': {'enum': ['ink', 'teal', 'berry']},
        'blocks': _array(_object({
            'id': identifier, 'order': {'type': 'integer', 'minimum': 1, 'maximum': 8192},
            'role': {'enum': ['heading', 'subheading', 'body', 'quote', 'list_item']}, 'ref': reference,
            **{key: {'type': 'integer', 'minimum': 0 if key in ('x', 'y') else 1, 'maximum': 12000}
               for key in ('x', 'y', 'width', 'height')},
        }, ('id', 'order', 'role', 'ref', 'x', 'y', 'width', 'height')), 8192),
    }, ('width', 'height', 'blocks'))
    return {
        'text_custom': _object({'source': source, 'layout': layout}, ('source', 'layout')),
        'reading': _object({
            'source': source,
            'layout': _object({'width': width, 'refs': _array(reference, 8192)}),
        }, ('source',)),
        'table': _object({
            'columns': _array(_object({
                'id': identifier, 'label': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
                'unit': {'type': 'string', 'maxLength': 4000}, 'key': {'type': 'boolean'},
            }, ('id', 'label')), 12),
            'rows': _array(_object({
                'id': identifier,
                'cells': {'type': 'array', 'minItems': 1, 'maxItems': 12,
                          'items': {'type': ['string', 'number', 'null'], 'maxLength': 250000}},
            }, ('id', 'cells'))),
            'layout': _object({'width': width}),
        }, ('columns', 'rows')),
    }


def document_registration_schema(kind=None):
    schemas = document_data_schemas()
    selected = [kind] if kind else DOCUMENT_TYPES
    return {'oneOf': [_object({
        'id': {'type': 'string', 'pattern': '^[a-z][a-z0-9_-]{0,76}$',
               'not': {'pattern': '^(con|prn|aux|nul|com[1-9]|lpt[1-9])$'}},
        'type': {'const': name}, 'data': schemas[name],
    }, ('id', 'type', 'data')) for name in selected]}


@lru_cache(maxsize=1)
def _contracts():
    return json.loads(Path(__file__).with_suffix('.json').read_text(encoding='utf-8'))


def render_input_schema():
    schema = deepcopy(_contracts()['render_schema'])
    registration = schema['properties']['registration']
    legacy = list(registration['properties']['type']['enum'])
    legacy_required = registration['required']
    registration['required'] = ['id', 'type', 'data']
    registration['properties']['type']['enum'].extend(DOCUMENT_TYPES)
    # Keep the discriminator outside allOf: existing selected-form readers remove
    # allOf after selecting data, and must retain the correct envelope contract.
    registration['anyOf'] = [
        {'properties': {'type': {'enum': legacy}}, 'required': legacy_required},
        {'properties': {'type': {'enum': list(DOCUMENT_TYPES)}, 'id': {'maxLength': 77}},
         'propertyNames': {'enum': ['id', 'type', 'data']}},
    ]
    for kind, data in document_data_schemas().items():
        registration['allOf'].append({
            'if': {'required': ['type'], 'properties': {'type': {'const': kind}}},
            'then': {'properties': {'data': data}},
        })
    return schema


def chart_forms():
    return deepcopy(_contracts()['forms'])


def document_forms():
    """New fixed-tool forms, not an implicit expansion of frozen caller guidance."""
    forms = {}
    for kind, name in (('text_custom', '纯文本自定义结构'), ('reading', '标准阅读稿'), ('table', '标准表格')):
        forms[kind] = {
            'name': name, 'notationScope': '固定纯文本排版；不改写原文，不接受HTML、嵌图或复合图。',
            'semanticFields': {},
            'dataContract': [
                '仅id/type/data；不填写note、prototype、purpose、limits或虚构标题。',
                '原文source.paragraphs=[{id,text,position?}]；position_axis=paragraph|media。段号由原文顺序固定，media位置必须显式给出。',
                '引用{paragraph_id,start?,end?}以Unicode码点计数，半开区间；必须完整、有序、无重复和越界。',
                '自定义layout={width,height,blocks:[{id,order,role,ref,x,y,width,height}]}，坐标宽高均为逻辑像素，order从1开始；整稿只给一次布局参数。reading可省layout或refs，默认全部原文。',
                'table独立使用columns=[{id,label,unit?,key?}]、rows=[{id,cells:[字符串|有限数|null]}]；保留字符串数值格式及空值，不聚合、不补零。',
                '优先一张，超限最多两张；仍超限明确失败并保留文本，不截文、不缩小字号或扩大预算。',
            ], 'sources': [],
        }
    return forms
