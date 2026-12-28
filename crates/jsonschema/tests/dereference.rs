use std::error::Error;

use jsonschema::{
    Draft, OpenApi, ReferencingError, Registry, RegistryBuilder, Retrieve, Uri, ValidationOptions,
};
use serde_json::{json, Map, Value};
use test_case::test_case;

#[cfg(not(target_arch = "wasm32"))]
#[path = "generation/documents.rs"]
mod documents;

const ADDR_URI: &str = "https://example.com/address.json";

fn address_schema() -> Value {
    json!({
        "$id": ADDR_URI,
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "street": {"type": "string"},
            "city": {"type": "string"}
        },
        "required": ["street", "city"]
    })
}

fn registry_with_address() -> jsonschema::Registry<'static> {
    jsonschema::Registry::new()
        .add(ADDR_URI, address_schema())
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed")
}

#[test_case(
    json!({"$id": "#root", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}}),
    json!({"$id": "#root", "$defs": {"a": {"type": "string"}}, "type": "string"});
    "root_with_fragment_id"
)]
#[test_case(
    json!({"type": "string", "minLength": 1}),
    json!({"type": "string", "minLength": 1});
    "no_refs_unchanged"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {"a": {"type": "object"}},
        "dependencies": {"b": {"$ref": "#/$defs/a"}, "c": ["d"]}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {"a": {"type": "object"}},
        "dependencies": {"b": {"type": "object"}, "c": ["d"]}
    });
    "dependencies_in_draft_2019_09"
)]
#[test_case(
    json!({
        "$defs": {"a": {"type": "object"}},
        "dependencies": {"b": {"$ref": "#/$defs/a"}, "c": ["d"]}
    }),
    json!({
        "$defs": {"a": {"type": "object"}},
        "dependencies": {"b": {"type": "object"}, "c": ["d"]}
    });
    "dependencies_in_draft_2020_12"
)]
#[test_case(
    json!({
        "$defs": {
            "address": {
                "type": "object",
                "properties": {
                    "street": {"type": "string"},
                    "city": {"type": "string"}
                }
            }
        },
        "properties": {
            "home": {"$ref": "#/$defs/address"}
        }
    }),
    json!({
        "$defs": {
            "address": {
                "type": "object",
                "properties": {
                    "street": {"type": "string"},
                    "city": {"type": "string"}
                }
            }
        },
        "properties": {
            "home": {
                "type": "object",
                "properties": {
                    "street": {"type": "string"},
                    "city": {"type": "string"}
                }
            }
        }
    });
    "simple_fragment_ref_inlined"
)]
#[test_case(
    json!({
        "$defs": {
            "name": {"type": "string"},
            "person": {
                "type": "object",
                "properties": {
                    "first": {"$ref": "#/$defs/name"}
                }
            }
        },
        "$ref": "#/$defs/person"
    }),
    json!({
        "$defs": {
            "name": {"type": "string"},
            "person": {
                "type": "object",
                "properties": {
                    "first": {"type": "string"}
                }
            }
        },
        "type": "object",
        "properties": {
            "first": {"type": "string"}
        }
    });
    "nested_refs_fully_inlined"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/node.json",
        "type": "object",
        "properties": {
            "children": {
                "type": "array",
                "items": {"$ref": "https://example.com/node.json"}
            }
        }
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/node.json",
        "type": "object",
        "properties": {
            "children": {
                "type": "array",
                "items": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "https://example.com/node.json",
                    "type": "object",
                    "properties": {
                        "children": {
                            "type": "array",
                            "items": {"$ref": "https://example.com/node.json"}
                        }
                    }
                }
            }
        }
    });
    "circular_self_ref_left_in_place"
)]
#[test_case(
    json!({
        "$defs": {
            "item": {
                "type": "object",
                "properties": {
                    "next": {"$ref": "#/$defs/item"}
                }
            }
        },
        "$ref": "#/$defs/item"
    }),
    json!({
        "$defs": {
            "item": {
                "type": "object",
                "properties": {
                    "next": {
                        "type": "object",
                        "properties": {
                            "next": {"$ref": "#/$defs/item"}
                        }
                    }
                }
            }
        },
        "type": "object",
        "properties": {
            "next": {"$ref": "#/$defs/item"}
        }
    });
    "circular_fragment_ref_left_in_place"
)]
#[test_case(
    json!({
        "$defs": {
            "tag": {"type": "string"}
        },
        "properties": {
            "a": {"$ref": "#/$defs/tag"},
            "b": {"$ref": "#/$defs/tag"}
        }
    }),
    json!({
        "$defs": {
            "tag": {"type": "string"}
        },
        "properties": {
            "a": {"type": "string"},
            "b": {"type": "string"}
        }
    });
    "diamond_graph_both_paths_inlined"
)]
#[test_case(
    json!({
        "$defs": {
            "base": {"type": "integer"}
        },
        "properties": {
            "count": {
                "$ref": "#/$defs/base",
                "description": "how many"
            }
        }
    }),
    json!({
        "$defs": {
            "base": {"type": "integer"}
        },
        "properties": {
            "count": {"type": "integer", "description": "how many"}
        }
    });
    "sibling_keys_merged"
)]
#[test_case(
    json!({
        "$defs": {
            "tag": {"type": "string"}
        },
        "type": "array",
        "items": {"$ref": "#/$defs/tag"}
    }),
    json!({
        "$defs": {
            "tag": {"type": "string"}
        },
        "type": "array",
        "items": {"type": "string"}
    });
    "array_items_inlined"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {
            "name": {"type": "string"}
        },
        "properties": {
            "first": {"$ref": "#/definitions/name"}
        }
    }),
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {
            "name": {"type": "string"}
        },
        "properties": {
            "first": {"type": "string"}
        }
    });
    "draft4_schema"
)]
#[test_case(
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"x": {"const": {"$ref": "#/$defs/int"}}}
    }),
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"x": {"const": {"$ref": "#/$defs/int"}}}
    });
    "ref_in_const_is_data"
)]
#[test_case(
    json!({
        "$defs": {"int": {"type": "integer"}},
        "enum": [{"$ref": "#/$defs/int"}, 1]
    }),
    json!({
        "$defs": {"int": {"type": "integer"}},
        "enum": [{"$ref": "#/$defs/int"}, 1]
    });
    "ref_in_enum_is_data"
)]
#[test_case(
    json!({"default": {"$ref": "#/$defs/missing"}}),
    json!({"default": {"$ref": "#/$defs/missing"}});
    "ref_in_default_is_data"
)]
#[test_case(
    json!({"properties": {"x": {"examples": [{"$ref": "#/$defs/missing"}]}}}),
    json!({"properties": {"x": {"examples": [{"$ref": "#/$defs/missing"}]}}});
    "ref_in_examples_is_data"
)]
#[test_case(
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"x": {"$ref": "#/$defs/int", "default": {"$ref": "#/$defs/missing"}}}
    }),
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"x": {"type": "integer", "default": {"$ref": "#/$defs/missing"}}}
    });
    "ref_in_sibling_default_is_data"
)]
#[test_case(
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"const": {"$ref": "#/$defs/int"}}
    }),
    json!({
        "$defs": {"int": {"type": "integer"}},
        "properties": {"const": {"type": "integer"}}
    });
    "property_named_const_inlined"
)]
#[test_case(
    json!({
        "$defs": {"money": {"type": "number", "minimum": -1000}},
        "properties": {"subtotal": {"$ref": "#/$defs/money", "minimum": 0}}
    }),
    json!({
        "$defs": {"money": {"type": "number", "minimum": -1000}},
        "properties": {"subtotal": {"allOf": [{"type": "number", "minimum": -1000}], "minimum": 0}}
    });
    "colliding_sibling_kept_next_to_target"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {"money": {"minimum": -1000}},
        "properties": {"subtotal": {"$ref": "#/$defs/money", "minimum": 0}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {"money": {"minimum": -1000}},
        "properties": {"subtotal": {"allOf": [{"minimum": -1000}], "minimum": 0}}
    });
    "colliding_sibling_kept_next_to_target_draft2019_09"
)]
#[test_case(
    json!({
        "$defs": {"low": {"allOf": [{"minimum": -1000}]}},
        "properties": {"x": {"$ref": "#/$defs/low", "allOf": [{"minimum": 0}]}}
    }),
    json!({
        "$defs": {"low": {"allOf": [{"minimum": -1000}]}},
        "properties": {"x": {"allOf": [{"minimum": 0}, {"allOf": [{"minimum": -1000}]}]}}
    });
    "colliding_all_of_sibling_appends_target"
)]
#[test_case(
    json!({
        "$defs": {"any": true},
        "properties": {"x": {"$ref": "#/$defs/any", "minimum": 0}}
    }),
    json!({
        "$defs": {"any": true},
        "properties": {"x": {"allOf": [true], "minimum": 0}}
    });
    "boolean_target_keeps_siblings"
)]
#[test_case(
    json!({
        "$defs": {"any": true},
        "properties": {"x": {"$ref": "#/$defs/any"}}
    }),
    json!({
        "$defs": {"any": true},
        "properties": {"x": true}
    });
    "boolean_target_without_siblings_inlined"
)]
// Drafts 4 and 7 ignore `$ref` siblings
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"money": {"minimum": -1000}},
        "properties": {"subtotal": {"$ref": "#/definitions/money", "minimum": 0}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"money": {"minimum": -1000}},
        "properties": {"subtotal": {"minimum": -1000}}
    });
    "draft7_colliding_sibling_ignored"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"money": {"type": "number"}},
        "properties": {"subtotal": {"$ref": "#/definitions/money", "minimum": 0}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"money": {"type": "number"}},
        "properties": {"subtotal": {"type": "number"}}
    });
    "draft7_validating_sibling_ignored"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {"money": {"type": "number"}},
        "properties": {"subtotal": {"$ref": "#/definitions/money", "minimum": 0}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {"money": {"type": "number"}},
        "properties": {"subtotal": {"type": "number"}}
    });
    "draft4_validating_sibling_ignored"
)]
// Draft 7 ignores `$id` beside `$ref`, so it must not become the base URI of the result
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {"int": {"type": "integer"}},
        "description": "d",
        "$ref": "#/definitions/int"
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"int": {"type": "integer"}},
        "description": "d",
        "type": "integer"
    });
    "draft7_id_sibling_ignored"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "$anchor": "root",
        "$comment": "c",
        "$defs": {"int": {"type": "integer"}},
        "definitions": {},
        "title": "t",
        "description": "d",
        "default": 1,
        "examples": [1],
        "deprecated": true,
        "readOnly": true,
        "writeOnly": false,
        "$ref": "#/$defs/int"
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "$anchor": "root",
        "$comment": "c",
        "$defs": {"int": {"type": "integer"}},
        "definitions": {},
        "title": "t",
        "description": "d",
        "default": 1,
        "examples": [1],
        "deprecated": true,
        "readOnly": true,
        "writeOnly": false,
        "type": "integer"
    });
    "non_validating_siblings_merged"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "properties": {"item": {"$ref": "inner#item"}},
        "$defs": {
            "outer": {"$dynamicAnchor": "item", "type": "null"},
            "inner": {"$id": "inner", "$dynamicAnchor": "item", "type": "string"}
        }
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "properties": {
            "item": {"$id": "inner", "$dynamicAnchor": "item", "type": "string"}
        },
        "$defs": {
            "outer": {"$dynamicAnchor": "item", "type": "null"},
            "inner": {"$id": "inner", "$dynamicAnchor": "item", "type": "string"}
        }
    });
    "ref_to_dynamic_anchor_ignores_outer_anchor_of_that_name"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root",
        "properties": {"a": {"$ref": "#node"}},
        "$defs": {
            "node": {"$anchor": "node", "$ref": "other"},
            "other": {"$id": "other", "type": "string"}
        }
    }),
    json!({
        "$id": "https://example.com/root",
        "properties": {"a": {"$id": "other", "type": "string"}},
        "$defs": {
            "node": {"$anchor": "node", "allOf": [{"$id": "other", "type": "string"}]},
            "other": {"$id": "other", "type": "string"}
        }
    });
    "anchor_beside_ref_to_resource_with_id_stays_in_its_resource"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root",
        "properties": {"a": {"$ref": "other", "$defs": {"inner": {"$anchor": "inner"}}}},
        "$defs": {"other": {"$id": "other", "type": "string"}}
    }),
    json!({
        "$id": "https://example.com/root",
        "properties": {
            "a": {"$defs": {"inner": {"$anchor": "inner"}}, "allOf": [{"$id": "other", "type": "string"}]}
        },
        "$defs": {"other": {"$id": "other", "type": "string"}}
    });
    "defs_beside_ref_to_resource_with_id_stay_in_their_resource"
)]
#[test_case(
    json!({
        "$defs": {"a": {"$id": "own.json", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}}},
        "properties": {"value": {"$ref": "#/$defs/a"}}
    }),
    json!({
        "$defs": {"a": {"$id": "own.json", "$defs": {"a": {"type": "string"}}, "type": "string"}},
        "properties": {
            "value": {"$id": "own.json", "$defs": {"a": {"type": "string"}}, "type": "string"}
        }
    });
    "definition_of_nested_resource_with_same_pointer"
)]
#[test_case(
    json!({
        "$defs": {"a": {
            "$id": "own.json",
            "$ref": "#/$defs/a",
            "$defs": {"a": {"properties": {"next": {"$ref": "#/$defs/a"}}}}
        }},
        "properties": {"value": {"$ref": "#/$defs/a"}}
    }),
    json!({
        "$defs": {"a": {
            "$id": "own.json",
            "$defs": {"a": {"properties": {"next": {"properties": {"next": {"$ref": "#/$defs/a"}}}}}},
            "properties": {"next": {"$ref": "#/$defs/a"}}
        }},
        "properties": {"value": {
            "$id": "own.json",
            "$defs": {"a": {"properties": {"next": {"properties": {"next": {"$ref": "#/$defs/a"}}}}}},
            "properties": {"next": {"$ref": "#/$defs/a"}}
        }}
    });
    "circular_definition_of_nested_resource_with_same_pointer"
)]
#[test_case(
    json!({
        "$id": "https://example.com/node.json",
        "properties": {"left": {"$ref": "#"}, "right": {"$ref": "node.json"}}
    }),
    json!({
        "$id": "https://example.com/node.json",
        "properties": {
            "left": {
                "$id": "https://example.com/node.json",
                "properties": {"left": {"$ref": "#"}, "right": {"$ref": "node.json"}}
            },
            "right": {
                "$id": "https://example.com/node.json",
                "properties": {"left": {"$ref": "#"}, "right": {"$ref": "node.json"}}
            }
        }
    });
    "circular_schema_named_by_two_references"
)]
// Draft 7 ignores the `allOf`, so it stays as written
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"int": {"type": "integer"}},
        "properties": {"next": {"$ref": "#", "allOf": [{"$ref": "#/definitions/int"}]}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"int": {"type": "integer"}},
        "properties": {"next": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"int": {"type": "integer"}},
            "properties": {"next": {"$ref": "#", "allOf": [{"$ref": "#/definitions/int"}]}}
        }}
    });
    "draft7_reference_beside_circular_reference"
)]
// Draft 7 ignores the siblings of `$ref`, but references still lead to the definitions among them
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "$ref": "#/definitions/node",
        "definitions": {"node": {
            "definitions": {"name": {"type": "string"}},
            "properties": {"next": {"$ref": "#/definitions/node"}}
        }}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"node": {
            "definitions": {"name": {"type": "string"}},
            "properties": {"next": {
                "definitions": {"name": {"type": "string"}},
                "properties": {"next": {"$ref": "#/definitions/node"}}
            }}
        }},
        "allOf": [{
            "definitions": {"name": {"type": "string"}},
            "properties": {"next": {"$ref": "#/definitions/node"}}
        }]
    });
    "draft7_definitions_beside_reference_to_schema_with_definitions"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"int": {"$id": "https://example.com/int.json", "type": "integer"}},
        "properties": {"x": {
            "$ref": "#/definitions/int",
            "minimum": 0,
            "definitions": {"node": {
                "properties": {"next": {"$ref": "#/properties/x/definitions/node"}}
            }}
        }}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"int": {"$id": "https://example.com/int.json", "type": "integer"}},
        "properties": {"x": {
            "definitions": {"node": {
                "properties": {"next": {
                    "properties": {"next": {"$ref": "#/properties/x/definitions/node"}}
                }}
            }},
            "allOf": [{"$id": "https://example.com/int.json", "type": "integer"}]
        }}
    });
    "draft7_definitions_beside_reference_to_schema_with_id"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/modern/$defs/text",
        "definitions": {"modern": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"text": {"type": "string"}}
        }}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"modern": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"text": {"type": "string"}}
        }},
        "allOf": [{
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string"
        }]
    });
    "draft7_definitions_beside_reference_to_another_draft"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "x": {"a": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"list": {"prefixItems": [{"$ref": "#/x/a/$defs/text"}]}, "text": {"type": "string"}}
        }},
        "properties": {"p": {"$ref": "#/x/a/$defs/list"}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "x": {"a": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"list": {"prefixItems": [{"$ref": "#/x/a/$defs/text"}]}, "text": {"type": "string"}}
        }},
        "properties": {"p": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "prefixItems": [{"type": "string"}]
        }}
    });
    "draft2020_12_target_under_unknown_keyword_in_draft7_schema"
)]
// The first `allOf` branch refers to itself by its position
#[test_case(
    json!({
        "$defs": {"object": {"type": "object"}},
        "$ref": "#/$defs/object",
        "allOf": [{"required": ["x"], "properties": {"next": {"$ref": "#/allOf/0"}}}]
    }),
    json!({
        "$defs": {"object": {"type": "object"}},
        "allOf": [
            {
                "required": ["x"],
                "properties": {"next": {
                    "required": ["x"],
                    "properties": {"next": {"$ref": "#/allOf/0"}}
                }}
            },
            {"type": "object"}
        ]
    });
    "reference_to_all_of_branch"
)]
// The embedded resource is in Draft 7, which ignores `minimum` beside `$ref`
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"x": {
            "$id": "https://example.com/embedded.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"int": {"type": "integer"}},
            "allOf": [{"$ref": "#/definitions/int", "minimum": 5}]
        }}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"x": {
            "$id": "https://example.com/embedded.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"int": {"type": "integer"}},
            "allOf": [{"type": "integer"}]
        }}
    });
    "draft7_resource_in_draft2020_12_schema"
)]
// The embedded resource is in Draft 2020-12, where `prefixItems` holds schemas
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"x": {
            "$id": "https://example.com/embedded.json",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"int": {"type": "integer"}},
            "prefixItems": [{"$ref": "#/$defs/int", "minimum": 5}]
        }}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"x": {
            "$id": "https://example.com/embedded.json",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"int": {"type": "integer"}},
            "prefixItems": [{"allOf": [{"type": "integer"}], "minimum": 5}]
        }}
    });
    "draft2020_12_resource_in_draft7_schema"
)]
// The embedded resource is in Draft 4, where `id` is the identifier
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"x": {
            "id": "https://example.com/embedded.json",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"int": {"type": "integer"}},
            "allOf": [{"$ref": "#/definitions/int"}]
        }}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"x": {
            "id": "https://example.com/embedded.json",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"int": {"type": "integer"}},
            "allOf": [{"type": "integer"}]
        }}
    });
    "draft4_resource_in_draft2020_12_schema"
)]
// Draft 7 accepts an array in `items`, Draft 2020-12 does not
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"pair": {"items": [{"type": "string"}]}, "any": true}
        }},
        "properties": {
            "pair": {"$ref": "#/$defs/legacy/definitions/pair"},
            "any": {"$ref": "#/$defs/legacy/definitions/any"}
        }
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"pair": {"items": [{"type": "string"}]}, "any": true}
        }},
        "properties": {
            "pair": {"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"type": "string"}]},
            "any": true
        }
    });
    "reference_to_definition_of_draft7_schema"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {"$schema": "http://json-schema.org/draft-07/schema", "type": "string"}},
        "properties": {"x": {"$ref": "#/$defs/legacy"}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {"$schema": "http://json-schema.org/draft-07/schema", "type": "string"}},
        "properties": {"x": {"$schema": "http://json-schema.org/draft-07/schema", "type": "string"}}
    });
    "reference_to_schema_with_own_draft"
)]
// The keywords beside `$ref` are in Draft 2020-12, so they stay apart from the Draft 4 target
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {"$defs": {"int": {"type": "integer"}}, "$ref": "#/$defs/legacy/definitions/text"}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {
            "$defs": {"int": {"type": "integer"}},
            "allOf": [{"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}]
        }}
    });
    "definitions_beside_reference_to_another_draft"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {"$anchor": "text", "$ref": "#/$defs/legacy/definitions/text"}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {
            "$anchor": "text",
            "allOf": [{"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}]
        }}
    });
    "anchor_beside_reference_to_another_draft"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {"$id": "https://example.com/text.json", "$ref": "https://example.com/root.json#/$defs/legacy/definitions/text"}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "$defs": {"legacy": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"text": {"type": "string"}}
        }},
        "properties": {"x": {
            "$id": "https://example.com/text.json",
            "allOf": [{"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}]
        }}
    });
    "id_beside_reference_to_another_draft"
)]
#[test_case(
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "legacy": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "definitions": {"text": {"type": "string"}}
            },
            "alias": {"$ref": "#/$defs/legacy/definitions/text"}
        },
        "properties": {"x": {"$anchor": "text", "$ref": "#/$defs/alias"}}
    }),
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "legacy": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "definitions": {"text": {"type": "string"}}
            },
            "alias": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}
        },
        "properties": {"x": {
            "$anchor": "text",
            "allOf": [{"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}]
        }}
    });
    "anchor_beside_reference_that_leads_to_another_draft"
)]
#[test_case(
    json!({
        "$defs": {
            "a": {"properties": {"b": {"$ref": "#/$defs/b"}}},
            "b": {"items": {"$ref": "#/$defs/a"}}
        }
    }),
    json!({
        "$defs": {
            "a": {"properties": {"b": {"items": {"properties": {"b": {"$ref": "#/$defs/b"}}}}}},
            "b": {"items": {"properties": {"b": {"items": {"$ref": "#/$defs/a"}}}}}
        }
    });
    "definitions_that_refer_to_each_other"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "additionalProperties": {"$ref": "#/definitions/other"},
        "definitions": {
            "list": {"items": {"$ref": "#/definitions/item"}},
            "item": {
                "$ref": "#/definitions/list",
                "definitions": {"other": {"$ref": "#/definitions/other"}}
            },
            "other": {"not": {"$ref": "#/definitions/list"}}
        }
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "additionalProperties": {
            "not": {
                "items": {
                    "$ref": "#/definitions/list",
                    "definitions": {"other": {"$ref": "#/definitions/other"}}
                }
            }
        },
        "definitions": {
            "list": {
                "items": {
                    "definitions": {"other": {"not": {"items": {"$ref": "#/definitions/item"}}}},
                    "items": {"$ref": "#/definitions/item"}
                }
            },
            "item": {
                "definitions": {
                    "other": {
                        "not": {
                            "items": {
                                "$ref": "#/definitions/list",
                                "definitions": {"other": {"$ref": "#/definitions/other"}}
                            }
                        }
                    }
                },
                "items": {
                    "$ref": "#/definitions/list",
                    "definitions": {"other": {"$ref": "#/definitions/other"}}
                }
            },
            "other": {
                "not": {
                    "items": {
                        "$ref": "#/definitions/list",
                        "definitions": {"other": {"$ref": "#/definitions/other"}}
                    }
                }
            }
        }
    });
    "definitions_beside_draft7_reference_in_a_cycle"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root.json",
        "additionalProperties": {"$ref": "item.json#/$defs/a"},
        "not": {"$ref": "#/$defs/list"},
        "$defs": {
            "a": {"items": {"$ref": "item.json#/$defs/b"}},
            "list": {"$defs": {"a": {"$ref": "#/$defs/a"}}},
            "item": {
                "$id": "item.json",
                "$defs": {
                    "a": {"not": {"$ref": "root.json#/$defs/a"}},
                    "b": {"$ref": "root.json#/$defs/list", "$defs": {"a": {"$ref": "#/$defs/a"}}}
                }
            }
        }
    }),
    json!({
        "$id": "https://example.com/root.json",
        "additionalProperties": {"not": {"items": {"$defs": {"a": {"$ref": "#/$defs/a"}}}}},
        "not": {
            "$defs": {
                "a": {
                    "items": {
                        "$defs": {"a": {"not": {"$ref": "https://example.com/root.json#/$defs/a"}}},
                        "$ref": "https://example.com/root.json#/$defs/list"
                    }
                }
            }
        },
        "$defs": {
            "a": {
                "items": {
                    "$defs": {"a": {"not": {"items": {"$ref": "item.json#/$defs/b"}}}},
                    "allOf": [{"$defs": {"a": {"items": {"$ref": "item.json#/$defs/b"}}}}]
                }
            },
            "list": {"$defs": {"a": {"items": {"$defs": {"a": {"$ref": "#/$defs/a"}}}}}},
            "item": {
                "$id": "item.json",
                "$defs": {
                    "a": {
                        "not": {
                            "items": {
                                "$defs": {"a": {"not": {"$ref": "root.json#/$defs/a"}}},
                                "allOf": [
                                    {
                                        "$defs": {
                                            "a": {
                                                "$ref": "https://example.com/root.json#/$defs/a"
                                            }
                                        }
                                    }
                                ]
                            }
                        }
                    },
                    "b": {
                        "$defs": {
                            "a": {
                                "not": {
                                    "items": {
                                        "$defs": {"a": {"$ref": "#/$defs/a"}},
                                        "allOf": [
                                            {
                                                "$defs": {
                                                    "a": {
                                                        "$ref": "https://example.com/root.json#/$defs/a"
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }
                            }
                        },
                        "allOf": [
                            {
                                "$defs": {
                                    "a": {
                                        "items": {
                                            "$defs": {"a": {"not": {"$ref": "root.json#/$defs/a"}}},
                                            "$ref": "root.json#/$defs/list"
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            }
        }
    });
    "same_definitions_beside_references_in_a_cycle"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root.json",
        "items": {"$ref": "tree.json#/$defs/a"},
        "$defs": {
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "a": {"items": {"$dynamicRef": "#"}, "not": {"$ref": "#/$defs/b"}},
                    "b": {"$dynamicRef": "#"}
                }
            }
        }
    }),
    json!({
        "$id": "https://example.com/root.json",
        "items": {
            "items": {
                "$defs": {
                    "a": {"items": {"$dynamicRef": "#"}, "not": {"$dynamicRef": "#"}},
                    "b": {"$dynamicRef": "#"}
                },
                "$id": "tree.json"
            },
            "not": {
                "$defs": {
                    "a": {"items": {"$dynamicRef": "#"}, "not": {"$ref": "#/$defs/b"}},
                    "b": {"$dynamicRef": "#"}
                },
                "$id": "tree.json"
            }
        },
        "$defs": {
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "a": {"items": {"$dynamicRef": "#"}, "not": {"$dynamicRef": "#"}},
                    "b": {"$dynamicRef": "#"}
                }
            }
        }
    });
    "target_with_dynamic_reference_below_its_resource"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"node": {"$id": "#node", "properties": {"next": {"$ref": "#node"}}}},
        "properties": {"a": {"$ref": "#node", "title": "A"}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "node": {
                "$id": "#node",
                "properties": {"next": {"$id": "#node", "properties": {"next": {"$ref": "#node"}}}}
            }
        },
        "properties": {
            "a": {"title": "A", "allOf": [{"$id": "#node", "properties": {"next": {"$ref": "#node"}}}]}
        }
    });
    "title_beside_draft7_reference_to_circular_anchor"
)]
#[test_case(
    json!({
        "$defs": {"node": {"$id": "https://example.com/node", "properties": {"next": {"$ref": "#"}}}},
        "properties": {"a": {"$ref": "https://example.com/node", "$comment": "A"}}
    }),
    json!({
        "$defs": {
            "node": {
                "$id": "https://example.com/node",
                "properties": {
                    "next": {
                        "$id": "https://example.com/node",
                        "properties": {"next": {"$ref": "#"}}
                    }
                }
            }
        },
        "properties": {
            "a": {
                "$id": "https://example.com/node",
                "properties": {"next": {"$ref": "#"}},
                "$comment": "A"
            }
        }
    });
    "comment_beside_reference_to_circular_target_with_id"
)]
#[test_case(
    json!({"properties": {"a": {"$dynamicRef": 1}}}),
    json!({"properties": {"a": {"$dynamicRef": 1}}});
    "dynamic_reference_that_is_not_a_string"
)]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference(schema: Value, expected: Value) {
    assert_eq!(jsonschema::dereference(&schema).unwrap(), expected);
}

// The same definitions stay once, others with the same name keep the target apart
#[test_case(
    json!({"x": {"anyOf": [{"type": "integer"}]}}),
    json!({"$defs": {"x": {"anyOf": [{"type": "integer"}]}}, "minimum": 1});
    "same"
)]
#[test_case(
    json!({"x": true}),
    json!({
        "$defs": {"x": true},
        "allOf": [{"$defs": {"x": {"anyOf": [{"type": "integer"}]}}, "minimum": 1}]
    });
    "boolean"
)]
#[test_case(
    json!({"x": {"anyOf": [{"type": "integer"}, true]}}),
    json!({
        "$defs": {"x": {"anyOf": [{"type": "integer"}, true]}},
        "allOf": [{"$defs": {"x": {"anyOf": [{"type": "integer"}]}}, "minimum": 1}]
    });
    "more_branches"
)]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference_beside_definitions_of_the_target(definitions: Value, expected: Value) {
    let registry = Registry::new()
        .add(
            "https://example.com/types.json",
            json!({
                "$defs": {
                    "integer": {"type": "integer"},
                    "target": {
                        "$defs": {"x": {"anyOf": [{"$ref": "#/$defs/integer"}]}},
                        "minimum": 1
                    }
                }
            }),
        )
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let dereferenced = jsonschema::options()
        .with_registry(&registry)
        .dereference(&json!({
            "items": {
                "$ref": "https://example.com/types.json#/$defs/target",
                "$defs": definitions
            }
        }))
        .expect("dereferences");
    assert_eq!(dereferenced, json!({"items": expected}));
}

// Merging these would let a sibling change what the target accepts, or the reverse
#[test_case(json!({"additionalProperties": false}), json!({"properties": {"b": {}}}); "additional_properties_beside_properties")]
#[test_case(json!({"unevaluatedProperties": false}), json!({"properties": {"b": {}}}); "unevaluated_properties_beside_properties")]
#[test_case(json!({"items": false}), json!({"prefixItems": [{}]}); "items_beside_prefix_items")]
#[test_case(json!({"then": {"minimum": 0}}), json!({"if": {"type": "number"}}); "then_beside_if")]
#[test_case(json!({"contains": {"type": "string"}}), json!({"minContains": 2}); "contains_beside_min_contains")]
#[test_case(json!({"type": "number"}), json!({"custom": 1}); "custom_keyword")]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference_keeps_target_apart_from_validating_siblings(target: Value, siblings: Value) {
    let mut schema = json!({"$defs": {"target": target.clone()}, "$ref": "#/$defs/target"});
    let mut expected = json!({"$defs": {"target": target.clone()}, "allOf": [target]});
    for (key, value) in siblings.as_object().expect("siblings are an object") {
        schema[key] = value.clone();
        expected[key] = value.clone();
    }
    assert_eq!(jsonschema::dereference(&schema).unwrap(), expected);
}

#[test]
fn test_dereference_with_registry() {
    // Dereferences through a caller-supplied registry.
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": ADDR_URI
    });
    let registry = registry_with_address();
    let result = jsonschema::options()
        .with_registry(&registry)
        .dereference(&schema)
        .expect("dereference failed");
    assert_eq!(
        result,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": ADDR_URI,
            "type": "object",
            "properties": {
                "street": {"type": "string"},
                "city": {"type": "string"}
            },
            "required": ["street", "city"]
        })
    );
}

#[test]
fn test_dereference_document_with_two_addresses() {
    // Its relative reference leads to `a/item.json` or to `b/item.json`
    let list = json!({"items": {"$ref": "item.json"}});
    let item = json!({"not": {"$ref": "../b/list.json"}});
    let text = json!({"type": "string"});
    let registry = Registry::new()
        .extend([
            ("https://example.com/a/list.json", &list),
            ("https://example.com/b/list.json", &list),
            ("https://example.com/a/item.json", &item),
            ("https://example.com/b/item.json", &text),
        ])
        .expect("resources should be accepted")
        .prepare()
        .expect("registry build failed");
    let result = jsonschema::options()
        .with_registry(&registry)
        .dereference(&json!({
            "$id": "https://example.com/root.json",
            "additionalProperties": {"$ref": "a/item.json"},
            "not": {"$ref": "a/list.json"}
        }))
        .expect("dereference failed");
    assert_eq!(
        result,
        json!({
            "$id": "https://example.com/root.json",
            "additionalProperties": {"not": {"items": {"type": "string"}}},
            "not": {"items": {"not": {"$ref": "https://example.com/b/list.json"}}}
        })
    );
}

#[test]
fn test_dereference_target_with_draft_from_registry() {
    let registry = Registry::new()
        .add(
            ADDR_URI,
            Draft::Draft7.create_resource(json!({"items": [{"type": "string"}]})),
        )
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let dereferenced = jsonschema::options()
        .with_registry(&registry)
        .dereference(&json!({"properties": {"address": {"$ref": ADDR_URI}}}))
        .expect("dereference failed");
    assert_eq!(
        dereferenced,
        json!({"properties": {"address": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": [{"type": "string"}]
        }}})
    );
}

#[test_case(
    &json!({"properties": {"x": {"$ref": "https://example.com/document.json#/$defs/text"}}}),
    &json!({"properties": {"x": {
        "$schema": "https://example.com/meta.json",
        "properties": {"y": {"type": "integer"}}
    }}});
    "definition of a document"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"inner": {
            "$schema": "https://example.com/meta.json",
            "$defs": {"text": {"type": "string"}}
        }},
        "properties": {"x": {"$ref": "#/$defs/inner/$defs/text"}}
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"inner": {
            "$schema": "https://example.com/meta.json",
            "$defs": {"text": {"type": "string"}}
        }},
        "properties": {"x": {"$schema": "https://example.com/meta.json", "type": "string"}}
    });
    "definition of a subschema"
)]
#[test_case(
    &json!({
        "$schema": "https://example.com/meta.json",
        "properties": {"x": {"$ref": "https://example.com/document.json#/$defs/text"}}
    }),
    &json!({
        "$schema": "https://example.com/meta.json",
        "properties": {"x": {"properties": {"y": {"type": "integer"}}}}
    });
    "same meta-schema around the reference"
)]
#[test_case(
    &json!({
        "$schema": "https://example.com/other-meta.json",
        "properties": {"x": {"$ref": "https://example.com/document.json#/$defs/text"}}
    }),
    &json!({
        "$schema": "https://example.com/other-meta.json",
        "properties": {"x": {
            "$schema": "https://example.com/meta.json",
            "properties": {"y": {"type": "integer"}}
        }}
    });
    "another custom meta-schema around the reference"
)]
#[test_case(
    &json!({
        "$schema": "https://example.com/meta.json",
        "properties": {"x": {"$ref": "https://example.com/number.json"}}
    }),
    &json!({
        "$schema": "https://example.com/meta.json",
        "properties": {"x": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "number"
        }}
    });
    "standard draft under a custom meta-schema"
)]
fn test_dereference_target_under_custom_meta_schema(schema: &Value, expected: &Value) {
    let meta_schema = json!({"$schema": "https://json-schema.org/draft/2020-12/schema"});
    let registry = Registry::new()
        .add("https://example.com/meta.json", &meta_schema)
        .expect("meta-schema should be accepted")
        .add("https://example.com/other-meta.json", &meta_schema)
        .expect("meta-schema should be accepted")
        .add(
            "https://example.com/document.json",
            json!({
                "$schema": "https://example.com/meta.json",
                "$defs": {
                    "text": {"properties": {"y": {"$ref": "#/$defs/int"}}},
                    "int": {"type": "integer"}
                }
            }),
        )
        .expect("document should be accepted")
        .add("https://example.com/number.json", json!({"type": "number"}))
        .expect("document should be accepted")
        .prepare()
        .expect("registry build failed");
    let dereferenced = jsonschema::options()
        .with_registry(&registry)
        .dereference(schema)
        .expect("dereference failed");
    assert_eq!(&dereferenced, expected);
}

#[test]
fn test_dereference_root_reference_under_custom_meta_schema() {
    let registry = Registry::new()
        .add(
            "https://example.com/meta.json",
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema"}),
        )
        .expect("meta-schema should be accepted")
        .add(ADDR_URI, json!({"type": "object"}))
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let dereferenced = jsonschema::options()
        .with_registry(&registry)
        .dereference(&json!({"$schema": "https://example.com/meta.json", "$ref": ADDR_URI}))
        .expect("dereference failed");
    assert_eq!(
        dereferenced,
        json!({
            "$schema": "https://example.com/meta.json",
            "allOf": [{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object"
            }]
        })
    );
}

#[test]
fn test_unknown_ref_returns_error() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/does-not-exist.json"
    });
    let err = jsonschema::dereference(&schema).unwrap_err();
    assert!(matches!(err, ReferencingError::Unretrievable { .. }));
}

#[test_case(json!({"prefixItems": vec![json!({}); 2000]}); "schemas")]
#[test_case(json!({"enum": vec![0; 2000]}); "data_in_a_schema")]
#[test_case(json!(vec![0; 2000]); "array_instead_of_a_schema")]
fn test_dereference_too_large_output(shared: Value) {
    // Each definition refers twice to the next one
    let mut definitions = Map::new();
    for index in 0..11 {
        let next = json!({"$ref": format!("#/$defs/{}", index + 1)});
        definitions.insert(index.to_string(), json!({"prefixItems": [next, next]}));
    }
    definitions.insert("11".to_string(), shared);
    let result = jsonschema::dereference(&json!({"$defs": definitions}));
    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        Some("Dereferenced schema is larger than the limit of 5000000 JSON values")
    );
}

// Spawning a thread with a set stack size is unsupported on wasm targets.
#[cfg(not(target_arch = "wasm32"))]
fn dereference_on_small_stack(schema: Value) -> Result<Value, ReferencingError> {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || jsonschema::dereference(&schema))
        .expect("thread should start")
        .join()
        .expect("thread should finish")
}

#[cfg(not(target_arch = "wasm32"))]
#[test_case(&json!({}), &json!({"type": "string"}); "only_references")]
#[test_case(&json!({"title": "a"}), &json!({"type": "string", "title": "a"}); "references_beside_a_title")]
fn test_dereference_long_reference_chain(siblings: &Value, expected: &Value) {
    let length = 10_000;
    let mut definitions = Map::new();
    let mut dereferenced = Map::new();
    for index in 0..length {
        let mut definition = siblings.clone();
        definition["$ref"] = json!(format!("#/$defs/{}", index + 1));
        definitions.insert(index.to_string(), definition);
        dereferenced.insert(index.to_string(), expected.clone());
    }
    definitions.insert(length.to_string(), json!({"type": "string"}));
    dereferenced.insert(length.to_string(), json!({"type": "string"}));
    let output = dereference_on_small_stack(json!({
        "properties": {"a": {"$ref": "#/$defs/0"}},
        "$defs": definitions
    }));
    assert_eq!(
        output.expect("dereferencing should succeed"),
        json!({"properties": {"a": expected}, "$defs": dereferenced})
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test_case(|schema| json!({"properties": {"a": schema}}); "in_properties")]
#[test_case(|schema| json!({"allOf": [schema]}); "in_all_of")]
fn test_dereference_long_chain_of_nested_references(nest: fn(Value) -> Value) {
    let length = 200;
    // Definitions under `$defs` would each hold the rest of the chain
    let mut components = Map::new();
    let mut expected = json!({"type": "string"});
    for index in 0..length {
        let reference = json!({"$ref": format!("#/components/{}", index + 1)});
        components.insert(index.to_string(), nest(reference));
        expected = nest(expected);
    }
    components.insert(length.to_string(), json!({"type": "string"}));
    let output = dereference_on_small_stack(json!({
        "not": {"$ref": "#/components/0"},
        "components": components
    }));
    assert_eq!(
        output.expect("dereferencing should succeed"),
        json!({"not": expected, "components": components})
    );
}

// Each reference nests the output one level deeper, below the root.
#[test_case(499, None; "at_the_limit")]
#[test_case(500, Some("Dereferenced schema is nested deeper than the limit of 500 levels"); "past_the_limit")]
#[test_case(100_000, Some("Dereferenced schema is nested deeper than the limit of 500 levels"); "far_past_the_limit")]
fn test_dereference_deeply_nested_output(length: usize, expected: Option<&str>) {
    let mut components = Map::new();
    for index in 0..length {
        let reference = json!({"$ref": format!("#/components/{}", index + 1)});
        components.insert(index.to_string(), json!({"not": reference}));
    }
    components.insert(length.to_string(), json!({"type": "string"}));
    let result = jsonschema::dereference(
        &json!({"not": {"$ref": "#/components/0"}, "components": components}),
    );
    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        expected
    );
}

#[test]
fn test_dereference_many_references_to_one_definition() {
    let definitions = json!({"0": {"enum": vec![0; 3000]}, "1": {"type": "string"}});
    let schema = json!({"$defs": definitions, "allOf": vec![json!({"$ref": "#/$defs/1"}); 2000]});
    assert_eq!(
        jsonschema::dereference(&schema).expect("dereferencing should succeed"),
        json!({"$defs": definitions, "allOf": vec![json!({"type": "string"}); 2000]})
    );
}

#[test]
fn test_dereference_documents_that_all_refer_to_each_other() {
    // Inlining them in every order exceeds the limit
    let properties: Map<_, _> = (0..10)
        .map(|index| {
            (
                index.to_string(),
                json!({"$ref": format!("{index}.json#/$defs/node")}),
            )
        })
        .chain([("value".to_string(), json!({"$dynamicRef": "#value"}))])
        .collect();
    let documents = (0..10).map(|index| {
        let document = json!({
            "$dynamicAnchor": "value",
            "maximum": index,
            "$defs": {"node": {"properties": properties}}
        });
        (format!("https://example.com/{index}.json"), document)
    });
    let registry = Registry::new()
        .extend(documents)
        .and_then(RegistryBuilder::prepare)
        .expect("valid registry");
    let schema =
        json!({"properties": {"node": {"$ref": "https://example.com/0.json#/$defs/node"}}});
    let result = jsonschema::options()
        .with_registry(&registry)
        .dereference(&schema);
    assert_eq!(result.expect("dereferencing should succeed"), schema);
}

#[test]
fn test_mutual_recursion_left_in_place() {
    // `a` and `b` refer to each other.
    let schema = json!({
        "$defs": {
            "a": {
                "type": "object",
                "properties": {
                    "b": {"$ref": "#/$defs/b"}
                }
            },
            "b": {
                "type": "object",
                "properties": {
                    "a": {"$ref": "#/$defs/a"}
                }
            }
        },
        "$ref": "#/$defs/a"
    });
    let result = jsonschema::dereference(&schema).unwrap();
    // Top-level $ref to a is inlined
    assert_eq!(result["type"], "object");
    // b is inlined inside a
    assert_eq!(result["properties"]["b"]["type"], "object");
    // `a` inside `b` closes the cycle and stays a `$ref`.
    assert_eq!(
        result["properties"]["b"]["properties"]["a"]["$ref"],
        "#/$defs/a"
    );
}

// `C` declares `$id`, so the `$ref` closing the cycle lands under another base than the one it is written under
#[test_case(
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {
            "A": {"properties": {"b": {"$ref": "#/$defs/C"}}},
            "C": {
                "$id": "inner.json",
                "$defs": {"C": {"type": "string"}},
                "type": "array",
                "items": {"$ref": "root.json#/$defs/A"}
            }
        },
        "properties": {"a": {"$ref": "#/$defs/C"}}
    }),
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {
            "A": {"properties": {"b": {
                "$id": "inner.json",
                "$defs": {"C": {"type": "string"}},
                "type": "array",
                "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/$defs/C"}}}
            }}},
            "C": {
                "$id": "inner.json",
                "$defs": {"C": {"type": "string"}},
                "type": "array",
                "items": {"properties": {"b": {
                    "$id": "inner.json",
                    "$defs": {"C": {"type": "string"}},
                    "type": "array",
                    "items": {"$ref": "root.json#/$defs/A"}
                }}}
            }
        },
        "properties": {"a": {
            "$id": "inner.json",
            "$defs": {"C": {"type": "string"}},
            "type": "array",
            "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/$defs/C"}}}
        }}
    });
    "inner_resource_with_same_pointer"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {
            "A": {"properties": {"b": {"$ref": "#/$defs/C"}}},
            "C": {
                "$id": "inner.json",
                "type": "array",
                "items": {"$ref": "root.json#/$defs/A"}
            }
        },
        "properties": {"a": {"$ref": "#/$defs/C"}}
    }),
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {
            "A": {"properties": {"b": {
                "$id": "inner.json",
                "type": "array",
                "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/$defs/C"}}}
            }}},
            "C": {
                "$id": "inner.json",
                "type": "array",
                "items": {"properties": {"b": {
                    "$id": "inner.json",
                    "type": "array",
                    "items": {"$ref": "root.json#/$defs/A"}
                }}}
            }
        },
        "properties": {"a": {
            "$id": "inner.json",
            "type": "array",
            "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/$defs/C"}}}
        }}
    });
    "inner_resource_without_pointer_target"
)]
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "A": {"properties": {"b": {"$ref": "#/definitions/C"}}},
            "C": {
                "$id": "inner.json",
                "definitions": {"C": {"type": "string"}},
                "type": "array",
                "items": {"$ref": "root.json#/definitions/A"}
            }
        },
        "properties": {"a": {"$ref": "#/definitions/C"}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "A": {"properties": {"b": {
                "$id": "inner.json",
                "definitions": {"C": {"type": "string"}},
                "type": "array",
                "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/definitions/C"}}}
            }}},
            "C": {
                "$id": "inner.json",
                "definitions": {"C": {"type": "string"}},
                "type": "array",
                "items": {"properties": {"b": {
                    "$id": "inner.json",
                    "definitions": {"C": {"type": "string"}},
                    "type": "array",
                    "items": {"$ref": "root.json#/definitions/A"}
                }}}
            }
        },
        "properties": {"a": {
            "$id": "inner.json",
            "definitions": {"C": {"type": "string"}},
            "type": "array",
            "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/definitions/C"}}}
        }}
    });
    "draft7_inner_resource_with_same_pointer"
)]
#[test_case(
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {"C": {
            "$id": "inner/",
            "type": "array",
            "items": {"properties": {"b": {"$ref": "../root.json#/$defs/C"}}}
        }},
        "properties": {"a": {"$ref": "#/$defs/C"}}
    }),
    json!({
        "$id": "https://example.com/root.json",
        "$defs": {"C": {
            "$id": "inner/",
            "type": "array",
            "items": {"properties": {"b": {
                "$id": "inner/",
                "type": "array",
                "items": {"properties": {"b": {"$ref": "https://example.com/root.json#/$defs/C"}}}
            }}}
        }},
        "properties": {"a": {
            "$id": "inner/",
            "type": "array",
            "items": {"properties": {"b": {"$ref": "../root.json#/$defs/C"}}}
        }}
    });
    "inner_resource_with_directory_id"
)]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference_cycle_under_another_base(schema: Value, expected: Value) {
    let dereferenced = jsonschema::dereference(&schema).unwrap();
    let original = jsonschema::validator_for(&schema).unwrap();
    let validator = jsonschema::validator_for(&dereferenced).unwrap();
    for instance in [json!({"a": [{"b": []}]}), json!({"a": [{"b": "text"}]})] {
        assert_eq!(validator.is_valid(&instance), original.is_valid(&instance));
    }
    assert_eq!(dereferenced, expected);
}

// `other.json#/$defs/a` refers to itself, and other keywords beside that `$ref` hold references
#[test_case(
    json!({
        "a": {"properties": {"n": {"$ref": "#/$defs/a", "allOf": [{"$ref": "#/$defs/b"}]}}},
        "b": {"required": ["x"]}
    }),
    json!({"properties": {"n": {
        "$ref": "https://example.com/dir/other.json#/$defs/a",
        "allOf": [{"required": ["x"]}]
    }}});
    "reference"
)]
#[test_case(
    json!({
        "a": {"properties": {"n": {
            "$ref": "#/$defs/a",
            "allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/tree"}]
        }}},
        "tree": {"properties": {"n": {"$ref": "#/$defs/tree"}}, "required": ["x"]}
    }),
    json!({"properties": {"n": {
        "$ref": "https://example.com/dir/other.json#/$defs/a",
        "allOf": [
            {"$ref": "https://example.com/dir/other.json#/$defs/a"},
            {
                "properties": {"n": {"$ref": "https://example.com/dir/other.json#/$defs/tree"}},
                "required": ["x"]
            }
        ]
    }}});
    "circular_references"
)]
#[test_case(
    json!({
        "a": {"properties": {"n": {
            "$ref": "#/$defs/a",
            "$anchor": "named",
            "$defs": {"c": {"$anchor": "inner", "$ref": "#/$defs/b"}},
            "allOf": [{"$ref": "#inner"}]
        }}},
        "b": {"required": ["x"]}
    }),
    json!({"properties": {"n": {
        "$ref": "https://example.com/dir/other.json#/$defs/a",
        "$defs": {"c": {"required": ["x"]}},
        "allOf": [{"required": ["x"]}]
    }}});
    "definitions_and_anchors"
)]
#[test_case(
    json!({"a": {"properties": {"n": {
        "$id": "own/",
        "$ref": "../other.json#/$defs/a",
        "allOf": [{"$ref": "item.json"}]
    }}}}),
    json!({"properties": {"n": {
        "$id": "own/",
        "$ref": "https://example.com/dir/other.json#/$defs/a",
        "allOf": [{"required": ["x"]}]
    }}});
    "id"
)]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference_beside_circular_reference(definitions: Value, expected: Value) {
    let registry = Registry::new()
        .add(
            "https://example.com/dir/other.json",
            json!({"$defs": definitions}),
        )
        .expect("resource should be accepted")
        .add(
            "https://example.com/dir/own/item.json",
            json!({"required": ["x"]}),
        )
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_registry(&registry);
    let schema = json!({"$ref": "https://example.com/dir/other.json#/$defs/a"});
    let dereferenced = options.dereference(&schema).expect("dereferences");
    assert_eq!(dereferenced, expected);
    let original = options.build(&schema).expect("original schema builds");
    let validator = options
        .build(&dereferenced)
        .expect("dereferenced schema builds");
    for instance in [
        json!({"n": {"x": 1}}),
        json!({"n": {}}),
        json!({"n": {"x": 1, "n": {}}}),
    ] {
        assert_eq!(validator.is_valid(&instance), original.is_valid(&instance));
    }
}

// Each resource that `item.json` can name accepts only its own URI
#[test_case(
    json!({
        "$defs": {"a": {"$id": "own/", "allOf": [{"$ref": "item.json"}]}},
        "properties": {"value": {"$ref": "#/$defs/a"}}
    }),
    json!({
        "$defs": {"a": {"$id": "own/", "allOf": [{"enum": ["https://example.com/own/item.json"]}]}},
        "properties": {
            "value": {"$id": "own/", "allOf": [{"enum": ["https://example.com/own/item.json"]}]}
        }
    });
    "pointer"
)]
// Without `$schema`, the item is in Draft 2020-12
#[test_case(
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {"a": {"id": "own/", "allOf": [{"$ref": "item.json"}]}},
        "properties": {"value": {"$ref": "#/definitions/a"}}
    }),
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {"a": {"id": "own/", "allOf": [{"$schema": "https://json-schema.org/draft/2020-12/schema", "enum": ["https://example.com/own/item.json"]}]}},
        "properties": {
            "value": {"id": "own/", "allOf": [{"$schema": "https://json-schema.org/draft/2020-12/schema", "enum": ["https://example.com/own/item.json"]}]}
        }
    });
    "draft4_pointer"
)]
#[test_case(
    json!({
        "$defs": {"a": {"$id": "own/", "$ref": "item.json"}},
        "properties": {"value": {"$ref": "own/"}}
    }),
    json!({
        "$defs": {"a": {"$id": "own/", "enum": ["https://example.com/own/item.json"]}},
        "properties": {"value": {"$id": "own/", "enum": ["https://example.com/own/item.json"]}}
    });
    "id"
)]
#[test_case(
    json!({
        "$defs": {"a": {"$id": "own/", "allOf": [{"$id": "own/", "$ref": "item.json"}]}},
        "properties": {"value": {"$ref": "#/$defs/a"}}
    }),
    json!({
        "$defs": {
            "a": {
                "$id": "own/",
                "allOf": [{"$id": "own/", "enum": ["https://example.com/own/own/item.json"]}]
            }
        },
        "properties": {
            "value": {
                "$id": "own/",
                "allOf": [{"$id": "own/", "enum": ["https://example.com/own/own/item.json"]}]
            }
        }
    });
    "subschema_of_target_with_id"
)]
#[test_case(
    json!({"properties": {"value": {"$ref": "relative.json"}}}),
    json!({
        "properties": {"value": {"$id": "own/", "enum": ["https://example.com/own/item.json"]}}
    });
    "document_with_relative_id"
)]
#[test_case(
    json!({
        "components": {"a": {"$id": "own/", "anyOf": [
            {"$ref": "item.json"},
            {"type": "object", "properties": {"value": {"$ref": "#/components/a"}}}
        ]}},
        "properties": {"value": {"$ref": "#/components/a"}}
    }),
    json!({
        "components": {"a": {"$id": "own/", "anyOf": [
            {"$ref": "item.json"},
            {"type": "object", "properties": {"value": {"$ref": "#/components/a"}}}
        ]}},
        "properties": {"value": {"$id": "own/", "anyOf": [
            {"enum": ["https://example.com/item.json"]},
            {"type": "object", "properties": {
                "value": {"$ref": "https://example.com/root.json#/components/a"}
            }}
        ]}}
    });
    "cycle_through_ignored_id"
)]
#[test_case(
    json!({
        "$id": "own/",
        "properties": {"value": {"$ref": "item.json"}, "next": {"$ref": "#"}}
    }),
    json!({
        "$id": "own/",
        "properties": {
            "value": {"enum": ["https://example.com/own/item.json"]},
            "next": {
                "$id": "own/",
                "properties": {
                    "value": {"enum": ["https://example.com/own/item.json"]},
                    "next": {"$ref": "https://example.com/own/#"}
                }
            }
        }
    });
    "root"
)]
#[allow(clippy::needless_pass_by_value)]
fn test_dereference_target_with_id(schema: Value, expected: Value) {
    const ITEMS: [&str; 3] = [
        "https://example.com/item.json",
        "https://example.com/own/item.json",
        "https://example.com/own/own/item.json",
    ];
    let registry = Registry::new()
        .extend(ITEMS.map(|uri| (uri, json!({"enum": [uri]}))))
        .expect("resources should be accepted")
        .add(
            "https://example.com/relative.json",
            json!({"$id": "own/", "$ref": "item.json"}),
        )
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_registry(&registry);
    let dereferenced = options.dereference(&schema).expect("dereferences");
    let original = options.build(&schema).expect("original schema builds");
    let validator = options
        .build(&dereferenced)
        .expect("dereferenced schema builds");
    for uri in ITEMS {
        let instance = json!({"value": uri});
        assert_eq!(validator.is_valid(&instance), original.is_valid(&instance));
    }
    assert_eq!(dereferenced, expected);
}

#[test_case(
    &json!({
        "https://example.com/dir/node.json": {
            "$id": "nested/item.json",
            "properties": {"next": {"$ref": "#"}, "value": {"$ref": "value.json"}}
        },
        "https://example.com/dir/nested/value.json": {"type": "integer"}
    }),
    &json!({
        "$id": "https://example.com/dir/nested/item.json",
        "properties": {"next": {"$ref": "#"}, "value": {"type": "integer"}}
    });
    "recursive"
)]
#[test_case(
    &json!({
        "https://example.com/dir/node.json": {
            "properties": {
                "next": {"$id": "nested/item.json", "properties": {"value": {"$ref": "value.json"}}}
            }
        },
        "https://example.com/dir/nested/value.json": {"type": "integer"}
    }),
    &json!({
        "properties": {
            "next": {
                "$id": "https://example.com/dir/nested/item.json",
                "properties": {"value": {"type": "integer"}}
            }
        }
    });
    "subschema"
)]
#[test_case(
    &json!({
        "https://example.com/dir/node.json": {
            "$id": "nested/item.json",
            "$ref": "#/$defs/node",
            "properties": {"value": {"type": "integer"}},
            "$defs": {
                "node": {
                    "$id": "node.json",
                    "properties": {"next": {"properties": {"value": {"type": "integer"}}}}
                }
            }
        }
    }),
    &json!({
        "$id": "https://example.com/dir/nested/item.json",
        "properties": {"value": {"type": "integer"}},
        "$defs": {
            "node": {
                "$id": "node.json",
                "properties": {"next": {"properties": {"value": {"type": "integer"}}}}
            }
        },
        "allOf": [{
            "$id": "node.json",
            "properties": {"next": {"properties": {"value": {"type": "integer"}}}}
        }]
    });
    "beside_reference"
)]
#[test_case(
    &json!({
        "https://example.com/dir/node.json": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "id": "nested/item.json",
            "properties": {"next": {"$ref": "#"}, "value": {"type": "integer"}}
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "id": "https://example.com/dir/nested/item.json",
        "properties": {"next": {"$ref": "#"}, "value": {"type": "integer"}}
    });
    "draft4"
)]
#[test_case(
    &json!({
        "https://example.com/dir/node.json": {
            "properties": {
                "value": {"type": "integer"},
                "next": {"properties": {"value": {"type": "integer"}}}
            },
            "then": {"$id": "nested/item.json", "$ref": "value.json"}
        },
        "https://example.com/dir/nested/value.json": {"type": "integer"}
    }),
    &json!({
        "properties": {
            "value": {"type": "integer"},
            "next": {"properties": {"value": {"type": "integer"}}}
        },
        "then": {"$id": "https://example.com/dir/nested/item.json", "$ref": "value.json"}
    });
    "then_without_if"
)]
#[test_case(
    &json!({"https://example.com/dir/node.json": {
        "properties": {
            "value": {"type": "integer"},
            "next": {"properties": {"value": {"type": "integer"}}}
        },
        "else": {"$id": "nested/item.json", "type": "integer"}
    }}),
    &json!({
        "properties": {
            "value": {"type": "integer"},
            "next": {"properties": {"value": {"type": "integer"}}}
        },
        "else": {"$id": "https://example.com/dir/nested/item.json", "type": "integer"}
    });
    "else_without_if"
)]
#[test_case(
    &json!({"https://example.com/dir/node.json": {
        "properties": {
            "value": {"type": "integer"},
            "next": {"properties": {"value": {"type": "integer"}}}
        },
        "then": {"else": {"properties": {
            "outer": {"$id": "nested/", "properties": {"inner": {"$id": "item.json", "$ref": "#"}}}
        }}}
    }}),
    &json!({
        "properties": {
            "value": {"type": "integer"},
            "next": {"properties": {"value": {"type": "integer"}}}
        },
        "then": {"else": {"properties": {
            "outer": {
                "$id": "https://example.com/dir/nested/",
                "properties": {"inner": {"$id": "item.json", "$ref": "#"}}
            }
        }}}
    });
    "below_then_without_if"
)]
fn test_dereference_target_with_relative_id_under_urn(documents: &Value, expected: &Value) {
    let schema = json!({
        "$id": "urn:example:root",
        "properties": {"node": {"$ref": "https://example.com/dir/node.json"}}
    });
    let documents = documents.as_object().expect("documents by URI");
    let registry = Registry::new()
        .extend(documents)
        .expect("resources should be accepted")
        .prepare()
        .expect("registry build failed");
    let options = jsonschema::options().with_registry(&registry);
    let dereferenced = options.dereference(&schema).expect("dereferences");
    assert_eq!(
        dereferenced,
        json!({"$id": "urn:example:root", "properties": {"node": expected}})
    );
    let original = options.build(&schema).expect("original schema builds");
    let validator = jsonschema::validator_for(&dereferenced).expect("dereferenced schema builds");
    for (instance, is_valid) in [
        (json!({"node": {"value": 1, "next": {"value": 1}}}), true),
        (json!({"node": {"next": {"value": "a"}}}), false),
    ] {
        assert_eq!(original.is_valid(&instance), is_valid, "{instance}");
        assert_eq!(validator.is_valid(&instance), is_valid, "{instance}");
    }
}

// Draft 7 ignores the keywords beside `$ref`, but their identifiers still have to resolve.
#[test]
fn test_dereference_relative_id_beside_circular_reference_under_urn() {
    let schema = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "urn:example:root",
        "properties": {"node": {"$ref": "https://example.com/dir/node.json"}}
    });
    let registry = Registry::new()
        .add(
            "https://example.com/dir/node.json",
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "next": {
                        "$ref": "#",
                        "properties": {"name": {"$id": "name.json", "items": {"$ref": "#"}}}
                    }
                }
            }),
        )
        .expect("resource should be accepted")
        .prepare()
        .expect("registry build failed");
    let options = jsonschema::options().with_registry(&registry);
    let dereferenced = options.dereference(&schema).expect("dereferences");
    assert_eq!(
        dereferenced["properties"]["node"]["properties"]["next"],
        json!({
            "$ref": "https://example.com/dir/node.json#",
            "properties": {
                "name": {"$id": "https://example.com/dir/name.json", "items": {"$ref": "#"}}
            }
        })
    );
    // The circular reference still needs the registry
    let validator = options
        .build(&dereferenced)
        .expect("dereferenced schema builds");
    assert!(validator.is_valid(&json!({"node": {"next": {"next": {}}}})));
    assert!(!validator.is_valid(&json!({"node": {"next": {"next": 1}}})));
}

#[test_case(
    &json!({"properties": {"node": {"$ref": "node.json"}}}),
    &json!({
        "node.json": {
            "type": "object",
            "properties": {"next": {"$dynamicRef": "#"}, "node": false}
        }
    }),
    &json!({
        "properties": {
            "node": {
                "$id": "https://example.com/node.json",
                "type": "object",
                "properties": {"next": {"$dynamicRef": "#"}, "node": false}
            }
        }
    }),
    &json!({"node": {"next": {"next": {}}}}),
    &json!({"node": {"next": {"node": {}}}});
    "dynamic_reference_to_its_document"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"node": {"$ref": "node.json"}}
    }),
    &json!({
        "node.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "properties": {"next": {"$recursiveRef": "#"}, "node": false}
        }
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {
            "node": {
                "$id": "https://example.com/node.json",
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "type": "object",
                "properties": {"next": {"$recursiveRef": "#"}, "node": false}
            }
        }
    }),
    &json!({"node": {"next": {"next": {}}}}),
    &json!({"node": {"next": {"node": {}}}});
    "recursive_reference_to_its_document"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"node": {"$ref": "node.json"}}
    }),
    &json!({
        "node.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "properties": {
                "next": {"$schema": "https://example.com/meta.json", "$recursiveRef": "#"},
                "node": false
            }
        },
        "meta.json": {
            "$id": "https://example.com/meta.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema"
        }
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {
            "node": {
                "$id": "https://example.com/node.json",
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "type": "object",
                "properties": {
                    "next": {"$schema": "https://example.com/meta.json", "$recursiveRef": "#"},
                    "node": false
                }
            }
        }
    }),
    &json!({"node": {"next": {"next": {}}}}),
    &json!({"node": {"next": {"node": {}}}});
    "recursive_reference_under_a_custom_meta_schema"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/strict-tree.json",
        "$dynamicAnchor": "node",
        "$ref": "tree.json",
        "unevaluatedProperties": false
    }),
    &json!({
        "tree.json": {
            "$dynamicAnchor": "node",
            "properties": {"data": true, "next": {"$dynamicRef": "#node"}}
        }
    }),
    &json!({
        "$id": "https://example.com/strict-tree.json",
        "$dynamicAnchor": "node",
        "allOf": [{
            "$id": "https://example.com/tree.json",
            "$dynamicAnchor": "node",
            "properties": {"data": true, "next": {"$dynamicRef": "#node"}}
        }],
        "unevaluatedProperties": false
    }),
    &json!({"next": {"data": 1}}),
    &json!({"next": {"date": 1}});
    "dynamic_anchor_of_the_outer_document"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/a"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "a": {"$dynamicRef": "#name"},
                "name": {"$dynamicAnchor": "name", "type": "integer"}
            }
        }
    }),
    &json!({"properties": {"a": {"type": "integer"}}}),
    &json!({"a": 1}),
    &json!({"a": "b"});
    "definition_with_dynamic_reference"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "first.json#/$defs/a"}}}),
    &json!({
        "first.json": {
            "$defs": {"a": {"$ref": "second.json#/$defs/a"}, "name": {"maxLength": 1}}
        },
        "second.json": {
            "$defs": {
                "a": {"$ref": "third.json#/$defs/a"},
                "name": {"$dynamicAnchor": "name", "maxLength": 2}
            }
        },
        "third.json": {
            "$defs": {
                "a": {"$dynamicRef": "#name", "title": "Name"},
                "name": {"$dynamicAnchor": "name", "maxLength": 3}
            }
        }
    }),
    &json!({"properties": {"a": {"maxLength": 2, "title": "Name"}}}),
    &json!({"a": "ab"}),
    &json!({"a": "abc"});
    "dynamic_scope_of_definitions"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/list"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "list": {
                    "$dynamicAnchor": "list",
                    "type": "array",
                    "items": {"$dynamicRef": "#list"}
                }
            }
        }
    }),
    &json!({
        "properties": {
            "a": {"type": "array", "items": {"$ref": "https://example.com/types.json#list"}}
        }
    }),
    &json!({"a": [[]]}),
    &json!({"a": [[1]]});
    "circular_definition"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/a"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "a": {"$ref": "#/$defs/b", "$dynamicRef": "#name"},
                "b": {"minLength": 1},
                "name": {"$dynamicAnchor": "name", "maxLength": 2}
            }
        }
    }),
    &json!({"properties": {"a": {"allOf": [{"minLength": 1}, {"maxLength": 2}]}}}),
    &json!({"a": "ab"}),
    &json!({"a": "abc"});
    "dynamic_reference_beside_reference"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/name"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "b": {"minProperties": 1},
                "name": {
                    "$dynamicAnchor": "name",
                    "type": "object",
                    "properties": {"x": {"$ref": "#/$defs/b", "$dynamicRef": "#name"}}
                }
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "type": "object",
                "properties": {
                    "x": {
                        "allOf": [
                            {"minProperties": 1},
                            {"$ref": "https://example.com/types.json#name"}
                        ]
                    }
                }
            }
        }
    }),
    &json!({"a": {"x": {"x": {"y": 1}}}}),
    &json!({"a": {"x": {"x": {}}}});
    "circular_dynamic_reference_beside_reference"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "dir/a.json"}}}),
    &json!({
        "dir/a.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "b.json",
            "definitions": {
                "name": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$dynamicAnchor": "name"
                }
            }
        },
        "dir/b.json": false
    }),
    &json!({"properties": {"a": false}}),
    &json!({}),
    &json!({"a": 1});
    "document_with_dynamic_anchor_that_refers_to_false"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "outer.json#/$defs/a"}}
    }),
    &json!({
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "$defs": {"a": {"$ref": "inner.json#/$defs/a"}},
            "maxProperties": 1
        },
        "inner.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "$defs": {"a": {"properties": {"b": {"$recursiveRef": "#"}}}}
        }
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {
            "a": {
                "properties": {
                    "b": {
                        "$id": "https://example.com/outer.json",
                        "$schema": "https://json-schema.org/draft/2019-09/schema",
                        "$recursiveAnchor": true,
                        "$defs": {"a": {"$ref": "inner.json#/$defs/a"}},
                        "maxProperties": 1
                    }
                }
            }
        }
    }),
    &json!({"a": {"b": {"c": 1}}}),
    &json!({"a": {"b": {"c": 1, "d": 1}}});
    "recursive_scope_of_definitions"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/embedded/items"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "a": {
                    "type": "object",
                    "properties": {"next": {"$dynamicRef": "#/$defs/embedded/items"}}
                },
                "embedded": {"$id": "embedded.json", "items": {"$ref": "types.json#/$defs/a"}}
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "type": "object",
                "properties": {
                    "next": {"$ref": "https://example.com/types.json#/$defs/embedded/items"}
                }
            }
        }
    }),
    &json!({"a": {"next": {}}}),
    &json!({"a": {"next": 1}});
    "circular_pointer_into_embedded_resource"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/a"}}}),
    &json!({
        "outer.json": {
            "$defs": {
                "a": {
                    "$dynamicAnchor": "name",
                    "type": "object",
                    "properties": {"b": {"$ref": "inner.json#/$defs/b"}}
                }
            }
        },
        "inner.json": {
            "$defs": {
                "b": {"properties": {"next": {"$dynamicRef": "#name"}}},
                "name": {"$dynamicAnchor": "name"}
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "type": "object",
                "properties": {
                    "b": {"properties": {"next": {"$ref": "https://example.com/outer.json#name"}}}
                }
            }
        }
    }),
    &json!({"a": {"b": {"next": {}}}}),
    &json!({"a": {"b": {"next": 1}}});
    "circular_dynamic_anchor_of_another_document"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json#/$defs/a"}}}),
    &json!({
        "types.json": {
            "$defs": {
                "a": {"allOf": [{
                    "$id": "embedded.json",
                    "$dynamicRef": "#name",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
                }]},
                "name": {"$dynamicAnchor": "name", "maxLength": 2}
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "allOf": [{
                    "$id": "embedded.json",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}},
                    "maxLength": 2
                }]
            }
        }
    }),
    &json!({"a": "ab"}),
    &json!({"a": "abc"});
    "embedded_resource_in_definition"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/root.json",
        "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 2}},
        "properties": {"a": {
                    "$id": "embedded.json",
                    "$dynamicRef": "#name",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
                }}
    }),
    &json!({}),
    &json!({
        "$id": "https://example.com/root.json",
        "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 2}},
        "properties": {"a": {
                    "$id": "embedded.json",
                    "$dynamicRef": "#name",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
                }}
    }),
    &json!({"a": "ab"}),
    &json!({"a": "abc"});
    "embedded_resource_in_root"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/a"}}}),
    &json!({
        "outer.json": {
            "$defs": {
                "a": {"$ref": "inner.json"},
                "name": {"$dynamicAnchor": "name", "maxLength": 2}
            }
        },
        "inner.json": {
            "items": {"$dynamicRef": "#name"},
            "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
        }
    }),
    &json!({
        "properties": {
            "a": {
                "$id": "https://example.com/inner.json",
                "items": {"maxLength": 2},
                "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
            }
        }
    }),
    &json!({"a": ["ab"]}),
    &json!({"a": ["abc"]});
    "document_referenced_by_definition"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "types.json"}}}),
    &json!({"types.json": {"allOf": [{
                    "$id": "embedded.json",
                    "$dynamicRef": "#name",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
                }]}}),
    &json!({"properties": {"a": {"allOf": [{
                    "$id": "embedded.json",
                    "$dynamicRef": "#name",
                    "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 3}}
                }]}}}),
    &json!({"a": "abc"}),
    &json!({"a": "abcd"});
    "document_with_embedded_resource"
)]
#[test_case(
    &json!({
        "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 2}},
        "properties": {"a": {"$dynamicRef": "#name"}, "b": {"$ref": "other.json#/$defs/b"}}
    }),
    &json!({
        "other.json": {
            "$defs": {
                "b": {"then": {"$dynamicAnchor": "name", "items": {"$dynamicRef": "#item"}}},
                "item": {"$dynamicAnchor": "item"}
            }
        }
    }),
    &json!({
        "$defs": {"name": {"$dynamicAnchor": "name", "maxLength": 2}},
        "properties": {"a": {"$dynamicRef": "#name"}, "b": {"then": {"items": {"$dynamicRef": "#item"}}}}
    }),
    &json!({"a": "ab"}),
    &json!({"a": "abc"});
    "dynamic_anchor_in_then_without_if"
)]
#[test_case(
    &json!({"$defs": {"unused": {"$dynamicRef": "#/missing"}}, "properties": {"a": {"$ref": "types.json"}}}),
    &json!({"types.json": {"type": "string"}}),
    &json!({"$defs": {"unused": {"$dynamicRef": "#/missing"}}, "properties": {"a": {"type": "string"}}}),
    &json!({"a": "ab"}),
    &json!({"a": 1});
    "unresolvable_in_unused_definition"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/node"}}}),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {
                "node": {
                    "properties": {
                        "value": {"$dynamicRef": "#value"},
                        "next": {"$ref": "#/$defs/node"}
                    }
                }
            }
        }
    }),
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/node"}}}),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "circular_reference_in_another_document"
)]
#[test_case(
    &json!({
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}},
        "$defs": {
            "outer": {
                "$id": "outer.json",
                "$dynamicAnchor": "value",
                "maxLength": 2,
                "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
            },
            "inner": {
                "$id": "inner.json",
                "$dynamicAnchor": "value",
                "maxLength": 1,
                "$defs": {
                    "node": {
                        "properties": {
                            "value": {"$dynamicRef": "#value"},
                            "next": {"$ref": "#/$defs/node"}
                        }
                    }
                }
            }
        }
    }),
    &json!({}),
    &json!({
        "$defs": {
            "inner": {
                "$defs": {
                    "node": {
                        "properties": {
                            "next": {
                                "properties": {
                                    "next": {"$ref": "#/$defs/node"},
                                    "value": {"$dynamicRef": "#value"}
                                }
                            },
                            "value": {"$dynamicRef": "#value"}
                        }
                    }
                },
                "$dynamicAnchor": "value",
                "$id": "inner.json",
                "maxLength": 1
            },
            "outer": {
                "$defs": {
                    "node": {
                        "properties": {
                            "next": {"$ref": "https://example.com/inner.json#/$defs/node"},
                            "value": {"$dynamicRef": "#value"}
                        }
                    }
                },
                "$dynamicAnchor": "value",
                "$id": "outer.json",
                "maxLength": 2
            }
        },
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "circular_reference_in_embedded_resource"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "maxLength": 1,
            "$defs": {
                "node": {
                    "properties": {
                        "value": {"$recursiveRef": "#"},
                        "next": {"$ref": "#/$defs/node"}
                    }
                }
            }
        }
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "circular_reference_beside_recursive_reference"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/node"}}}),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$dynamicAnchor": "value",
            "$defs": {
                "kind": {"$dynamicAnchor": "kind", "maxLength": 1},
                "node": {
                    "properties": {
                        "kind": {"$dynamicRef": "#kind"},
                        "next": {"$ref": "#/$defs/node"}
                    }
                }
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "properties": {
                    "kind": {"maxLength": 1},
                    "next": {"$ref": "https://example.com/inner.json#/$defs/node"}
                }
            }
        }
    }),
    &json!({"a": {"next": {"next": {"kind": "a"}}}}),
    &json!({"a": {"next": {"next": {"kind": "ab"}}}});
    "circular_reference_beside_dynamic_reference_in_same_document"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/node"}}}),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {
                "node": {
                    "$dynamicAnchor": "node",
                    "properties": {
                        "value": {"$dynamicRef": "#value"},
                        "next": {"$dynamicRef": "#node"}
                    }
                }
            }
        }
    }),
    &json!({"properties": {"a": {"$ref": "outer.json#/$defs/node"}}}),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "circular_dynamic_reference_in_another_document"
)]
#[test_case(
    &json!({
        "$defs": {
            "x": {
                "$dynamicAnchor": "next",
                "properties": {"value": {"$ref": "value.json#/$defs/value"}}
            }
        },
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$defs": {
                "node": {"properties": {"next": {"$dynamicRef": "#next"}}},
                "x": {"$dynamicAnchor": "next"}
            }
        },
        "value.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {"value": {"$dynamicRef": "#value"}}
        }
    }),
    &json!({
        "$defs": {
            "x": {
                "$dynamicAnchor": "next",
                "properties": {"value": {"$ref": "value.json#/$defs/value"}}
            }
        },
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "dynamic_reference_to_reference_into_another_document"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}},
        "$defs": {
            "outer": {
                "$id": "outer.json",
                "$recursiveAnchor": true,
                "maxLength": 2,
                "$defs": {
                    "node": {
                        "properties": {
                            "value": {"$ref": "value.json"},
                            "next": {"$ref": "root.json#/properties/a"}
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "value.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "items": {"$recursiveRef": "#"}
        }
    }),
    &json!({
        "$defs": {
            "outer": {
                "$defs": {
                    "node": {
                        "properties": {
                            "next": {"$ref": "https://example.com/outer.json#/$defs/node"},
                            "value": {
                                "$id": "https://example.com/value.json",
                                "$recursiveAnchor": true,
                                "$schema": "https://json-schema.org/draft/2019-09/schema",
                                "items": {"$recursiveRef": "#"}
                            }
                        }
                    }
                },
                "$id": "outer.json",
                "$recursiveAnchor": true,
                "maxLength": 2
            }
        },
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"a": {"next": {"value": ["ab"]}}}),
    &json!({"a": {"next": {"value": ["abc"]}}});
    "circular_reference_to_document_with_recursive_anchor"
)]
#[test_case(
    &json!({
        "$ref": "tree.json",
        "properties": {"a": {"$ref": "#/$defs/node"}},
        "$defs": {"node": {"properties": {"list": {"$dynamicRef": "list.json"}}}}
    }),
    &json!({
        "tree.json": {"$dynamicAnchor": "value", "properties": {"list": {"$ref": "list.json"}}},
        "list.json": {
            "$id": "list.json",
            "properties": {"item": {"$ref": "item.json#/$defs/item"}}
        },
        "item.json": {
            "$defs": {
                "item": {"properties": {"value": {"$dynamicRef": "#value"}}},
                "value": {"$dynamicAnchor": "value", "maxLength": 2}
            }
        }
    }),
    &json!({
        "$defs": {"node": {"properties": {"list": {"$dynamicRef": "list.json"}}}},
        "allOf": [
            {
                "$dynamicAnchor": "value",
                "$id": "https://example.com/tree.json",
                "properties": {
                    "list": {
                        "$id": "list.json",
                        "properties": {"item": {"$ref": "item.json#/$defs/item"}}
                    }
                }
            }
        ],
        "properties": {"a": {"properties": {"list": {"$dynamicRef": "list.json"}}}}
    }),
    &json!({"a": {"list": {"item": {"value": "ab"}}}}),
    &json!({"a": {"list": {"item": {"value": "abc"}}}});
    "dynamic_reference_in_copy_of_resource"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {"$ref": "list.json#/$defs/start"},
            "b": {"$ref": "item.json#/$defs/item"}
        }
    }),
    &json!({
        "list.json": {
            "properties": {"value": {"$dynamicRef": "#value"}},
            "$defs": {
                "value": {"$dynamicAnchor": "value", "maxLength": 2},
                "start": {"properties": {"item": {"$ref": "item.json#/$defs/item"}}}
            }
        },
        "item.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {"item": {"properties": {"list": {"$ref": "list.json"}}}}
        }
    }),
    &json!({
        "properties": {
            "a": {
                "properties": {
                    "item": {
                        "properties": {
                            "list": {
                                "$defs": {
                                    "start": {
                                        "properties": {"item": {"$ref": "item.json#/$defs/item"}}
                                    },
                                    "value": {"$dynamicAnchor": "value", "maxLength": 2}
                                },
                                "$id": "https://example.com/list.json",
                                "properties": {"value": {"$dynamicRef": "#value"}}
                            }
                        }
                    }
                }
            },
            "b": {"$ref": "item.json#/$defs/item"}
        }
    }),
    &json!({"a": {"item": {"list": {"value": "ab"}}}, "b": {"list": {"value": "a"}}}),
    &json!({"b": {"list": {"value": "ab"}}});
    "document_with_circular_reference_reached_in_two_dynamic_scopes"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {"$ref": "entry.json#/$defs/entry"},
            "b": {"$ref": "list.json#/$defs/start"}
        }
    }),
    &json!({
        "entry.json": {
            "$defs": {"entry": {"properties": {"item": {"$ref": "item.json#/$defs/item"}}}}
        },
        "list.json": {
            "properties": {"value": {"$dynamicRef": "#value"}},
            "$defs": {
                "value": {"$dynamicAnchor": "value", "maxLength": 2},
                "start": {"$ref": "entry.json#/$defs/entry"}
            }
        },
        "item.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {"item": {"properties": {"list": {"$ref": "list.json"}}}}
        }
    }),
    &json!({
        "properties": {
            "a": {"properties": {"item": {"$ref": "https://example.com/item.json#/$defs/item"}}},
            "b": {
                "properties": {
                    "item": {
                        "properties": {
                            "list": {
                                "$defs": {
                                    "start": {"$ref": "entry.json#/$defs/entry"},
                                    "value": {"$dynamicAnchor": "value", "maxLength": 2}
                                },
                                "$id": "https://example.com/list.json",
                                "properties": {"value": {"$dynamicRef": "#value"}}
                            }
                        }
                    }
                }
            }
        }
    }),
    &json!({"a": {"item": {"list": {"value": "a"}}}, "b": {"item": {"list": {"value": "ab"}}}}),
    &json!({"a": {"item": {"list": {"value": "ab"}}}});
    "definition_reached_in_two_dynamic_scopes"
)]
#[test_case(
    &json!({
        "properties": {"a": {"$ref": "tree.json"}, "b": {"$dynamicRef": "list.json#/$defs/node"}}
    }),
    &json!({
        "tree.json": {
            "properties": {"list": {"$ref": "list.json"}},
            "$defs": {"value": {"$dynamicAnchor": "value", "maxLength": 3}}
        },
        "list.json": {"$id": "list.json", "$defs": {"node": {"$ref": "node.json#/$defs/node"}}},
        "node.json": {
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"properties": {"value": {"$ref": "value.json"}}}}
        },
        "value.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "items": {"$dynamicRef": "#value"}
        }
    }),
    &json!({
        "properties": {
            "a": {
                "$defs": {"value": {"$dynamicAnchor": "value", "maxLength": 3}},
                "$id": "https://example.com/tree.json",
                "properties": {
                    "list": {
                        "$defs": {"node": {"$ref": "node.json#/$defs/node"}},
                        "$id": "list.json"
                    }
                }
            },
            "b": {"$dynamicRef": "list.json#/$defs/node"}
        }
    }),
    &json!({"b": {"value": ["ab"]}}),
    &json!({"b": {"value": ["abc"]}});
    "dynamic_reference_to_its_own_resource_in_copy_of_resource"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor": true,
        "properties": {"a": {"$ref": "inner.json"}, "b": false},
        "$defs": {
            "inner": {
                "$id": "inner.json",
                "$recursiveAnchor": true,
                "properties": {"a": {"$recursiveRef": "#"}},
                "items": {"$ref": "root.json"}
            }
        }
    }),
    &json!({}),
    &json!({
        "$defs": {
            "inner": {
                "$id": "inner.json",
                "$recursiveAnchor": true,
                "items": {
                    "$defs": {
                        "inner": {
                            "$id": "inner.json",
                            "$recursiveAnchor": true,
                            "items": {"$ref": "root.json"},
                            "properties": {"a": {"$recursiveRef": "#"}}
                        }
                    },
                    "$id": "https://example.com/root.json",
                    "$recursiveAnchor": true,
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "properties": {
                        "a": {
                            "$id": "inner.json",
                            "$recursiveAnchor": true,
                            "items": {"$ref": "root.json"},
                            "properties": {"a": {"$recursiveRef": "#"}}
                        },
                        "b": false
                    }
                },
                "properties": {"a": {"$recursiveRef": "#"}}
            }
        },
        "$recursiveAnchor": true,
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {
            "a": {
                "$id": "inner.json",
                "$recursiveAnchor": true,
                "items": {
                    "$defs": {
                        "inner": {
                            "$id": "inner.json",
                            "$recursiveAnchor": true,
                            "items": {"$ref": "root.json"},
                            "properties": {"a": {"$recursiveRef": "#"}}
                        }
                    },
                    "$id": "https://example.com/root.json",
                    "$recursiveAnchor": true,
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "properties": {"a": {"$ref": "inner.json"}, "b": false}
                },
                "properties": {"a": {"$recursiveRef": "#"}}
            },
            "b": false
        }
    }),
    &json!({"a": {"a": {}}}),
    &json!({"a": {"a": {"b": 0}}});
    "copy_of_embedded_resource_in_copy_of_root"
)]
#[test_case(
    &json!({
        "properties": {"a": {"$ref": "tree.json#/$defs/node"}},
        "$defs": {
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "properties": {"b": false, "tree": {"$ref": "#"}}
                    },
                    "node": {"$ref": "node.json"}
                }
            }
        }
    }),
    &json!({
        "node.json": {
            "$dynamicAnchor": "value",
            "properties": {"value": {"$dynamicRef": "#value"}}
        }
    }),
    &json!({
        "$defs": {
            "tree": {
                "$defs": {
                    "node": {
                        "allOf": [
                            {
                                "$dynamicAnchor": "value",
                                "$id": "https://example.com/node.json",
                                "properties": {"value": {"$dynamicRef": "#value"}}
                            }
                        ]
                    },
                    "value": {
                        "$dynamicAnchor": "value",
                        "properties": {
                            "b": false,
                            "tree": {
                                "$defs": {
                                    "node": {
                                        "allOf": [
                                            {
                                                "$dynamicAnchor": "value",
                                                "$id": "https://example.com/node.json",
                                                "properties": {"value": {"$dynamicRef": "#value"}}
                                            }
                                        ]
                                    },
                                    "value": {"properties": {"b": false, "tree": {"$ref": "#"}}}
                                },
                                "$id": "tree.json"
                            }
                        }
                    }
                },
                "$id": "tree.json"
            }
        },
        "properties": {"a": {"$ref": "tree.json#/$defs/node"}}
    }),
    &json!({"a": {"value": {}}}),
    &json!({"a": {"value": {"b": 0}}});
    "reference_to_document_in_place_of_embedded_schema"
)]
#[test_case(
    &json!({
        "properties": {"node": {"$ref": "node.json"}, "list": {"$ref": "list.json"}}
    }),
    &json!({
        "node.json": {
            "properties": {
                "next": {"$ref": "#"},
                "item": {"$ref": "list.json#/$defs/item"}
            }
        },
        "list.json": {
            "$dynamicAnchor": "value",
            "type": "array",
            "$defs": {"item": {"$ref": "item.json"}}
        },
        "item.json": {
            "$schema": "http://json-schema.org/draft-04/schema#",
            "id": "https://example.com/item.json",
            "properties": {"value": {"$ref": "value.json#/$defs/value"}}
        },
        "value.json": {
            "$dynamicAnchor": "value",
            "type": "integer",
            "$defs": {"value": {"$dynamicRef": "#value"}}
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$defs": {
                    "item": {
                        "allOf": [
                            {
                                "$schema": "http://json-schema.org/draft-04/schema#",
                                "id": "https://example.com/item.json",
                                "properties": {
                                    "value": {"$ref": "value.json#/$defs/value"}
                                }
                            }
                        ]
                    }
                },
                "$dynamicAnchor": "value",
                "$id": "https://example.com/list.json",
                "type": "array"
            },
            "node": {
                "properties": {
                    "item": {"$ref": "https://example.com/list.json#/$defs/item"},
                    "next": {"$ref": "https://example.com/node.json#"}
                }
            }
        }
    }),
    &json!({"node": {"next": {"item": {"value": []}}}}),
    &json!({"node": {"next": {"item": {"value": 1}}}});
    "reference_to_draft4_document_in_place_of_embedded_schema"
)]
#[test_case(
    &json!({
        "properties": {"node": {"$ref": "node.json"}, "list": {"$ref": "list.json"}}
    }),
    &json!({
        "node.json": {
            "properties": {
                "next": {"$ref": "#"},
                "item": {"$ref": "list.json#/$defs/item"}
            }
        },
        "list.json": {
            "$dynamicAnchor": "value",
            "type": "array",
            "$defs": {"item": {"$ref": "item.json"}}
        },
        "item.json": {
            "id": "https://example.com/item.json",
            "properties": {"value": {"$ref": "value.json#/$defs/value"}}
        },
        "value.json": {
            "$dynamicAnchor": "value",
            "type": "integer",
            "$defs": {"value": {"$dynamicRef": "#value"}}
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$defs": {
                    "item": {
                        "id": "https://example.com/item.json",
                        "properties": {"value": {"$dynamicRef": "#value"}}
                    }
                },
                "$dynamicAnchor": "value",
                "$id": "https://example.com/list.json",
                "type": "array"
            },
            "node": {
                "properties": {
                    "item": {"$ref": "https://example.com/list.json#/$defs/item"},
                    "next": {"$ref": "https://example.com/node.json#"}
                }
            }
        }
    }),
    &json!({"node": {"next": {"item": {"value": []}}}}),
    &json!({"node": {"next": {"item": {"value": 1}}}});
    "reference_to_document_with_unknown_id_keyword"
)]
#[test_case(
    &json!({
        "properties": {
            "node": {"$ref": "outer.json#/$defs/node"},
            "list": {"$ref": "list.json"}
        }
    }),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "type": "string",
            "$defs": {"node": {"$ref": "node.json#/$defs/node"}}
        },
        "node.json": {
            "$dynamicAnchor": "value",
            "type": "integer",
            "$defs": {
                "node": {
                    "properties": {
                        "value": {"$dynamicRef": "#value"},
                        "next": {"$ref": "#/$defs/node"},
                        "item": {"$dynamicRef": "list.json#/$defs/item"}
                    }
                }
            }
        },
        "list.json": {
            "$dynamicAnchor": "item",
            "type": "array",
            "$defs": {"item": {"$ref": "item.json"}}
        },
        "item.json": {
            "$id": "https://example.com/item.json",
            "$dynamicAnchor": "item",
            "properties": {"parent": {"$dynamicRef": "#item"}}
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$defs": {
                    "item": {
                        "allOf": [
                            {
                                "$dynamicAnchor": "item",
                                "$id": "https://example.com/item.json",
                                "properties": {"parent": {"$dynamicRef": "#item"}}
                            }
                        ]
                    }
                },
                "$dynamicAnchor": "item",
                "$id": "https://example.com/list.json",
                "type": "array"
            },
            "node": {"$ref": "outer.json#/$defs/node"}
        }
    }),
    &json!({"node": {"item": {"parent": []}}}),
    &json!({"node": {"item": {"parent": {}}}});
    "dynamic_reference_with_json_pointer_to_document_in_place_of_embedded_schema"
)]
#[test_case(
    &json!({
        "properties": {
            "node": {"$ref": "outer.json#/$defs/node"},
            "list": {"$ref": "list.json"}
        }
    }),
    &json!({
        "outer.json": {
            "$dynamicAnchor": "value",
            "type": "string",
            "$defs": {"node": {"$ref": "node.json#/$defs/node"}}
        },
        "node.json": {
            "$dynamicAnchor": "value",
            "type": "integer",
            "$defs": {
                "node": {
                    "properties": {
                        "value": {"$dynamicRef": "#value"},
                        "next": {"$ref": "#/$defs/node"},
                        "item": {"$dynamicRef": "list.json#/$defs/item"}
                    }
                }
            }
        },
        "list.json": {
            "$id": "https://example.com/list.json",
            "type": "array",
            "$defs": {"item": {"$ref": "item.json"}}
        },
        "item.json": {
            "$id": "https://example.com/item.json",
            "$dynamicAnchor": "item",
            "properties": {"parent": {"$dynamicRef": "#item"}}
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$defs": {
                    "item": {
                        "$dynamicAnchor": "item",
                        "$id": "https://example.com/item.json",
                        "properties": {"parent": {"$dynamicRef": "#item"}}
                    }
                },
                "$id": "https://example.com/list.json",
                "type": "array"
            },
            "node": {"$ref": "outer.json#/$defs/node"}
        }
    }),
    &json!({"node": {"value": "a"}}),
    &json!({"node": {"value": 1}});
    "document_in_place_of_schema_embedded_in_resource_without_anchors"
)]
fn test_dereference_dynamic_reference(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    assert_dereferences(schema, documents, expected, valid, invalid);
}

// Before 2019-09, `$ref` overrides the keywords beside it.
#[test_case("http://json-schema.org/draft-04/schema#"; "draft4")]
#[test_case("http://json-schema.org/draft-06/schema#"; "draft6")]
#[test_case("http://json-schema.org/draft-07/schema#"; "draft7")]
fn test_dereference_circular_reference_below_an_overridden_keyword(draft: &str) {
    let schema = json!({
        "$schema": draft,
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/b", "properties": {"q": {}}}
        },
        "properties": {"p": {"$ref": "#/definitions/a/properties/q"}}
    });
    let expected = json!({
        "$schema": draft,
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
                }
            },
            "b": {},
            "c": {}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
        }
    });
    let valid = json!({"p": {"next": {"next": {}}}});
    let invalid = json!({"p": {"next": {"next": 1}}});
    assert_dereferences(&schema, &json!({}), &expected, &valid, &invalid);
}

#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
                }
            },
            "b": {"properties": {"q": {"type": "integer"}}}
        },
        "properties": {"p": {"$ref": "#/definitions/a/properties/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
                }
            },
            "b": {"properties": {"q": {"type": "integer"}}}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "pointer_leads_to_another_schema_in_target"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {
                        "type": "object",
                        "properties": {
                            "next": {"$ref": "#/definitions/a/properties/q"},
                            "text": {"$ref": "#/definitions/c/properties/text"}
                        }
                    }
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}
        },
        "properties": {"p": {"$ref": "#/definitions/a/properties/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {
                        "type": "object",
                        "properties": {
                            "next": {"$ref": "#/definitions/a/properties/q"},
                            "text": {"$ref": "#/definitions/c/properties/text"}
                        }
                    }
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}
        },
        "properties": {
            "p": {
                "type": "object",
                "properties": {"next": {"$ref": "#/definitions/a/properties/q"}, "text": {"type": "string"}}
            }
        }
    }),
    &json!({"p": {"next": {"next": {"text": ""}}}}),
    &json!({"p": {"next": {"next": {"text": 1}}}});
    "reference_in_overridden_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "definitions": {
                    "text": {"$ref": "#/definitions/c"},
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/definitions/q"}}}
                }
            },
            "b": true,
            "c": {"type": "string"}
        },
        "properties": {"p": {"$ref": "#/definitions/a/definitions/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "definitions": {
                    "text": {"$ref": "#/definitions/c"},
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/definitions/q"}}}
                }
            },
            "b": true,
            "c": {"type": "string"}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/definitions/q"}}}
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "definition_beside_reference_to_true"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$id": "a.json",
                "definitions": {
                    "n": {
                        "$ref": "#/definitions/b",
                        "properties": {
                            "q": {
                                "type": "object",
                                "properties": {"next": {"$ref": "#/definitions/n/properties/q"}}
                            }
                        }
                    },
                    "b": {}
                }
            }
        },
        "properties": {"p": {"$ref": "a.json#/definitions/n/properties/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$id": "a.json",
                "definitions": {
                    "n": {
                        "$ref": "#/definitions/b",
                        "properties": {
                            "q": {
                                "type": "object",
                                "properties": {"next": {"$ref": "#/definitions/n/properties/q"}}
                            }
                        }
                    },
                    "b": {}
                }
            }
        },
        "properties": {
            "p": {
                "type": "object",
                "properties": {"next": {"$ref": "https://example.com/a.json#/definitions/n/properties/q"}}
            }
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "embedded_resource"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "r": {
                        "$id": "r.json",
                        "definitions": {
                            "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/q"}}}
                        }
                    }
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "r.json#/definitions/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "r": {
                        "$id": "r.json",
                        "definitions": {
                            "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/q"}}}
                        }
                    }
                }
            },
            "b": {}
        },
        "properties": {
            "p": {
                "type": "object",
                "properties": {"next": {"$ref": "https://example.com/r.json#/definitions/q"}}
            }
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "resource_in_overridden_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "r": {
                        "$id": "r.json",
                        "definitions": {
                            "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/q"}}}
                        },
                        "allOf": [{"$ref": "#/definitions/q"}]
                    }
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "r.json"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {}, "b": {}},
        "properties": {
            "p": {
                "$id": "r.json",
                "allOf": [{"properties": {"next": {"$ref": "#/definitions/q"}}, "type": "object"}],
                "definitions": {
                    "q": {
                        "type": "object",
                        "properties": {
                            "next": {"type": "object", "properties": {"next": {"$ref": "#/definitions/q"}}}
                        }
                    }
                }
            }
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "inlined_resource"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"r": {"$id": "#r", "type": "object", "properties": {"next": {"$ref": "#r"}}}}
            },
            "b": {},
            "c": {
                "$ref": "#r",
                "properties": {
                    "q": {
                        "type": "object",
                        "properties": {"next": {"$ref": "#/definitions/c/properties/q"}, "r": {"$ref": "#r"}}
                    }
                }
            }
        },
        "properties": {"p": {"$ref": "#/definitions/c/properties/q"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"r": {"$id": "#r", "type": "object", "properties": {"next": {"$ref": "#r"}}}}
            },
            "b": {},
            "c": {
                "$ref": "#r",
                "properties": {
                    "q": {
                        "type": "object",
                        "properties": {"next": {"$ref": "#/definitions/c/properties/q"}, "r": {"$ref": "#r"}}
                    }
                }
            }
        },
        "properties": {
            "p": {
                "type": "object",
                "properties": {
                    "next": {"$ref": "#/definitions/c/properties/q"},
                    "r": {"$id": "#r", "type": "object", "properties": {"next": {"$ref": "#r"}}}
                }
            }
        }
    }),
    &json!({"p": {"next": {"r": {"next": {}}}}}),
    &json!({"p": {"next": {"r": {"next": 1}}}});
    "anchor_of_inlined_copy"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}, "b": {}},
        "unknown": {
            "type": "object",
            "properties": {"next": {"$ref": "#/unknown"}, "text": {"$ref": "#/definitions/a/properties/text"}}
        },
        "properties": {"p": {"$ref": "#/unknown"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}, "b": {}},
        "unknown": {
            "type": "object",
            "properties": {"next": {"$ref": "#/unknown"}, "text": {"$ref": "#/definitions/a/properties/text"}}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/unknown"}, "text": {"type": "string"}}}
        }
    }),
    &json!({"p": {"next": {"next": {"text": ""}}}}),
    &json!({"p": {"next": {"next": {"text": 1}}}});
    "through_unknown_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}, "b": {}},
        "then": {
            "type": "object",
            "properties": {"next": {"$ref": "#/then"}, "text": {"$ref": "#/definitions/a/properties/text"}}
        },
        "properties": {"p": {"$ref": "#/then"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}}, "b": {}},
        "then": {
            "type": "object",
            "properties": {"next": {"$ref": "#/then"}, "text": {"$ref": "#/definitions/a/properties/text"}}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/then"}, "text": {"type": "string"}}}
        }
    }),
    &json!({"p": {"next": {"next": {"text": ""}}}}),
    &json!({"p": {"next": {"next": {"text": 1}}}});
    "through_then_without_if"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/b",
        "definitions": {"b": {"properties": {"p": {"$ref": "#/properties/q"}}}},
        "properties": {"q": {"type": "object", "properties": {"next": {"$ref": "#/properties/q"}}}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/b",
        "definitions": {"b": {"properties": {"p": {"$ref": "#/properties/q"}}}},
        "properties": {"q": {"type": "object", "properties": {"next": {"$ref": "#/properties/q"}}}}
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "root"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "a": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "a.json",
                "definitions": {
                    "n": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}},
                    "b": {}
                }
            }
        },
        "properties": {"p": {"$dynamicRef": "a.json#/definitions/n/properties/text"}}
    }),
    &json!({}),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "a": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "a.json",
                "definitions": {
                    "n": {"$ref": "#/definitions/b", "properties": {"text": {"type": "string"}}},
                    "b": {}
                }
            }
        },
        "properties": {"p": {"$dynamicRef": "a.json#/definitions/n/properties/text"}}
    }),
    &json!({"p": ""}),
    &json!({"p": 1});
    "dynamic_reference"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "r": {
                        "$id": "r.json",
                        "allOf": [{"$ref": "#/definitions/c/properties/q"}],
                        "definitions": {
                            "b": {},
                            "c": {
                                "$ref": "#/definitions/b",
                                "properties": {
                                    "q": {
                                        "type": "object",
                                        "properties": {"next": {"$ref": "#/definitions/c/properties/q"}}
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "r.json"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"a": {}, "b": {}},
        "properties": {
            "p": {
                "$id": "r.json",
                "allOf": [{"properties": {"next": {"$ref": "#/definitions/c/properties/q"}}, "type": "object"}],
                "definitions": {
                    "b": {},
                    "c": {
                        "$ref": "#/definitions/b",
                        "properties": {
                            "q": {
                                "type": "object",
                                "properties": {"next": {"$ref": "#/definitions/c/properties/q"}}
                            }
                        }
                    }
                }
            }
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "schema_in_inlined_resource"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}},
                    "r": {"$ref": "r.json"}
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/a/properties/q"},
            "d": {"$ref": "#/definitions/b", "properties": {"r": {"$ref": "#/unknown/r"}}}
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"type": "string"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {},
            "b": {},
            "c": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}},
            "d": {}
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"type": "string"}}
    }),
    &json!({"p": ""}),
    &json!({"p": 1});
    "resource_only_below_unknown_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}},
                    "r": {"$ref": "text.json"}
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "#/definitions/a/properties/q"}}
    }),
    &json!({"types.json": {"definitions": {"text": {"$id": "text.json", "type": "string"}}}}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}},
                    "r": {"$ref": "text.json"}
                }
            },
            "b": {}
        },
        "properties": {
            "p": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
        }
    }),
    &json!({"p": {"next": {"next": {}}}}),
    &json!({"p": {"next": {"next": 1}}});
    "resource_in_registry"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "outer": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "outer.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "maxLength": 2
                    },
                    "node": {"$ref": "inner.json"}
                }
            },
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {
                        "$id": "#name",
                        "properties": {
                            "x": {
                                "$ref": "outer.json#/$defs/node"
                            }
                        }
                    }
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "#name"}}
    }),
    &json!({
        "inner.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"value": {"$dynamicAnchor": "value"}},
            "properties": {
                "value": {"$dynamicRef": "#value"},
                "next": {"$ref": "#"}
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "outer": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "outer.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "maxLength": 2
                    },
                    "node": {
                        "allOf": [
                            {
                                "$defs": {
                                    "value": {
                                        "$dynamicAnchor": "value"
                                    }
                                },
                                "$id": "https://example.com/inner.json",
                                "$schema": "https://json-schema.org/draft/2020-12/schema",
                                "properties": {
                                    "next": {
                                        "$ref": "#"
                                    },
                                    "value": {
                                        "$dynamicRef": "#value"
                                    }
                                }
                            }
                        ]
                    }
                }
            },
            "a": {
                "$ref": "#/definitions/b",
                "properties": {
                    "q": {
                        "$id": "#name",
                        "properties": {
                            "x": {
                                "$ref": "outer.json#/$defs/node"
                            }
                        }
                    }
                }
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "#name"}}
    }),
    &json!({"p": {"x": {"next": {"value": "ab"}}}}),
    &json!({"p": {"x": {"next": {"value": "abc"}}}});
    "anchor_with_a_changed_dynamic_scope"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "leaf.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"value": {"$dynamicAnchor": "value"}},
            "properties": {"value": {"$dynamicRef": "#value"}}
        },
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "value": {"$dynamicAnchor": "value", "maxLength": 2},
                "node": {"$ref": "middle.json"}
            }
        },
        "middle.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/middle.json",
            "properties": {
                "x": {
                    "$ref": "leaf.json",
                    "properties": {
                        "q": {
                            "properties": {
                                "next": {
                                    "$ref": "#/properties/x/properties/q"
                                }
                            }
                        }
                    }
                },
                "y": {"$ref": "#/properties/x/properties/q"}
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"p": {"x": {"value": "ab"}}}),
    &json!({"p": {"x": {"value": "abc"}}});
    "beside_reference_with_a_changed_dynamic_scope"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"o": {"$ref": "middle.json"}, "p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "leaf.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"value": {"$dynamicAnchor": "value"}},
            "properties": {"value": {"$dynamicRef": "#value"}}
        },
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "value": {"$dynamicAnchor": "value", "maxLength": 2},
                "node": {"$ref": "middle.json"}
            }
        },
        "middle.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/middle.json",
            "properties": {
                "x": {
                    "$ref": "leaf.json",
                    "properties": {
                        "q": {
                            "properties": {
                                "next": {
                                    "$ref": "#/properties/x/properties/q"
                                }
                            }
                        }
                    }
                },
                "y": {"$ref": "#/properties/x/properties/q"}
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {
            "o": {
                "$id": "https://example.com/middle.json",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {
                    "x": {
                        "$ref": "leaf.json",
                        "properties": {
                            "q": {
                                "properties": {
                                    "next": {
                                        "$ref": "#/properties/x/properties/q"
                                    }
                                }
                            }
                        }
                    },
                    "y": {
                        "properties": {
                            "next": {
                                "$ref": "#/properties/x/properties/q"
                            }
                        }
                    }
                }
            },
            "p": {"$ref": "outer.json#/$defs/node"}
        }
    }),
    &json!({"o": {"x": {"value": "abc"}}, "p": {"x": {"value": "ab"}}}),
    &json!({"p": {"x": {"value": "abc"}}});
    "beside_reference_with_a_changed_dynamic_scope_in_one_copy"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "outer": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "outer.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "maxLength": 2
                    },
                    "node": {"$ref": "leaf.json"}
                }
            }
        },
        "properties": {
            "p": {
                "$ref": "outer.json#/$defs/node",
                "properties": {
                    "q": {
                        "properties": {
                            "next": {
                                "$ref": "#/properties/p/properties/q"
                            }
                        }
                    }
                }
            },
            "o": {"$ref": "#/properties/p/properties/q"}
        }
    }),
    &json!({
        "leaf.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"value": {"$dynamicAnchor": "value"}},
            "properties": {"value": {"$dynamicRef": "#value"}}
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "outer": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "outer.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "maxLength": 2
                    },
                    "node": {
                        "allOf": [
                            {
                                "$defs": {
                                    "value": {
                                        "$dynamicAnchor": "value"
                                    }
                                },
                                "$id": "https://example.com/leaf.json",
                                "$schema": "https://json-schema.org/draft/2020-12/schema",
                                "properties": {
                                    "value": {
                                        "$dynamicRef": "#value"
                                    }
                                }
                            }
                        ]
                    }
                }
            }
        },
        "properties": {
            "p": {
                "$ref": "outer.json#/$defs/node",
                "properties": {
                    "q": {
                        "properties": {
                            "next": {
                                "$ref": "#/properties/p/properties/q"
                            }
                        }
                    }
                }
            },
            "o": {"properties": {"next": {"$ref": "#/properties/p/properties/q"}}}
        }
    }),
    &json!({"p": {"value": "ab"}}),
    &json!({"p": {"value": "abc"}});
    "beside_reference_to_an_inlined_resource"
)]
#[test_case(
    &json!({"properties": {"list": {"$ref": "list.json"}}}),
    &json!({
        "schemas.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "library.json",
            "properties": {
                "node": {
                    "$ref": "#",
                    "properties": {
                        "copy": {"$ref": "list.json"},
                        "list": {
                            "$id": "list.json",
                            "properties": {
                                "item": {
                                    "$ref": "library.json#/properties/alias/properties/item"
                                }
                            }
                        }
                    }
                },
                "alias": {
                    "$ref": "#/properties/node/properties/copy",
                    "properties": {
                        "item": {
                            "type": "object",
                            "properties": {"library": {"$ref": "#"}}
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$id": "list.json",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {
                    "item": {
                        "properties": {
                            "library": {
                                "$id": "library.json",
                                "$schema": "http://json-schema.org/draft-07/schema#",
                                "properties": {
                                    "alias": {
                                        "$ref": "#/properties/node/properties/copy",
                                        "properties": {
                                            "item": {
                                                "properties": {"library": {"$ref": "#"}},
                                                "type": "object"
                                            }
                                        }
                                    },
                                    "node": {
                                        "$ref": "#",
                                        "properties": {
                                            "copy": {"$ref": "list.json"},
                                            "list": {
                                                "$id": "list.json",
                                                "properties": {
                                                    "item": {
                                                        "$ref": "library.json#/properties/alias/properties/item"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "type": "object"
                    }
                }
            }
        }
    }),
    &json!({"list": {"item": {}}}),
    &json!({"list": {"item": 1}});
    "embedded_schema_beside_circular_reference"
)]
#[test_case(
    &json!({"properties": {"list": {"$ref": "library.json#list"}}}),
    &json!({
        "schemas.json": {
            "$schema": "http://json-schema.org/draft-06/schema#",
            "$id": "library.json",
            "properties": {
                "node": {
                    "$ref": "#",
                    "properties": {
                        "copy": {"$ref": "#list"},
                        "list": {
                            "$schema": "https://json-schema.org/draft/2020-12/schema",
                            "$anchor": "list",
                            "properties": {
                                "item": {
                                    "$ref": "library.json#/properties/alias/properties/item"
                                },
                                "next": {"$ref": "#list"}
                            }
                        }
                    }
                },
                "alias": {
                    "$ref": "#/properties/node/properties/copy",
                    "properties": {
                        "item": {
                            "type": "object",
                            "properties": {"library": {"$ref": "#"}}
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "properties": {
            "list": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "properties": {
                    "item": {
                        "$schema": "http://json-schema.org/draft-06/schema#",
                        "properties": {
                            "library": {
                                "$id": "library.json",
                                "$schema": "http://json-schema.org/draft-06/schema#",
                                "properties": {
                                    "alias": {
                                        "$ref": "#/properties/node/properties/copy",
                                        "properties": {
                                            "item": {
                                                "properties": {"library": {"$ref": "#"}},
                                                "type": "object"
                                            }
                                        }
                                    },
                                    "node": {
                                        "$ref": "#",
                                        "properties": {
                                            "copy": {"$ref": "#list"},
                                            "list": {
                                                "$anchor": "list",
                                                "$schema": "https://json-schema.org/draft/2020-12/schema",
                                                "properties": {
                                                    "item": {
                                                        "$ref": "library.json#/properties/alias/properties/item"
                                                    },
                                                    "next": {"$ref": "#list"}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "type": "object"
                    },
                    "next": {"$ref": "https://example.com/library.json#list"}
                }
            }
        }
    }),
    &json!({"list": {"item": {}}}),
    &json!({"list": {"item": 1}});
    "embedded_schema_with_anchor_beside_circular_reference"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/node",
        "items": {"$id": "leaf.json", "type": "string"},
        "definitions": {
            "node": {
                "type": "object",
                "properties": {
                    "next": {"$ref": "#/definitions/node", "items": {"$ref": "leaf.json"}}
                }
            }
        }
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/node",
        "items": {"$id": "leaf.json", "type": "string"},
        "definitions": {
            "node": {
                "type": "object",
                "properties": {
                    "next": {"$ref": "#/definitions/node", "items": {"$ref": "leaf.json"}}
                }
            }
        }
    }),
    &json!({"next": {"next": {}}}),
    &json!({"next": {"next": 1}});
    "reference_beside_circular_reference"
)]
fn test_dereference_remaining_reference_below_an_overridden_keyword(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    assert_dereferences(schema, documents, expected, valid, invalid);
}

// Draft 4 has no `if` or `$defs`, so a JSON Pointer that leads below them ignores the `id` there
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "definitions": {
            "a": {"if": {"id": "a.json", "type": "string", "properties": {"root": {"$ref": "#"}}}}
        },
        "properties": {"p": {"$ref": "#/definitions/a/if/properties/root"}}
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "definitions": {
            "a": {"if": {"id": "a.json", "type": "string", "properties": {"root": {"$ref": "#"}}}}
        },
        "properties": {
            "p": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "type": "object",
                "definitions": {
                    "a": {
                        "if": {
                            "id": "a.json",
                            "type": "string",
                            "properties": {"root": {"$ref": "#"}}
                        }
                    }
                },
                "properties": {"p": {"$ref": "#/definitions/a/if/properties/root"}}
            }
        }
    }),
    &json!({"p": {"p": {}}}),
    &json!({"p": {"p": 1}});
    "reference_that_leads_below_the_id"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "$defs": {
            "a": {
                "items": {"id": "a.json", "type": "string", "not": {"$ref": "#"}},
                "not": {"$ref": "b.json"}
            }
        },
        "properties": {"p": {"not": {"$ref": "#/$defs/a/items/not"}}}
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "$defs": {
            "a": {
                "items": {"id": "a.json", "type": "string", "not": {"$ref": "#"}},
                "not": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}
            }
        },
        "properties": {
            "p": {
                "not": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "type": "object",
                    "$defs": {
                        "a": {
                            "items": {"id": "a.json", "type": "string", "not": {"$ref": "#"}},
                            "not": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}
                        }
                    },
                    "properties": {"p": {"not": {"$ref": "#/$defs/a/items/not"}}}
                }
            }
        }
    }),
    &json!({"p": 1}),
    &json!({"p": {}});
    "id_in_a_nested_schema"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$defs": {"a": {"id": "a.json", "not": {"$ref": "b.json"}}},
        "properties": {
            "p": {"$ref": "a.json"},
            "q": {"properties": {"q": {"$ref": "#/properties/q"}}, "type": "object"}
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$defs": {"a": {"id": "a.json", "not": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}}},
        "properties": {
            "p": {"id": "a.json", "not": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}},
            "q": {
                "properties": {
                    "q": {"properties": {"q": {"$ref": "#/properties/q"}}, "type": "object"}
                },
                "type": "object"
            }
        }
    }),
    &json!({"p": "a", "q": {"q": {}}}),
    &json!({"p": 1});
    "reference_to_the_id"
)]
fn test_dereference_draft4_keyword_of_a_later_draft(
    schema: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let documents = json!({
        "b.json": {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}
    });
    assert_dereferences(schema, &documents, expected, valid, invalid);
}

#[test_case(
    &json!({"properties": {"a": {"$ref": "document.json#/definitions/any"}, "b": {"$ref": "document.json#/definitions/none"}}}),
    &json!({"properties": {"a": {}, "b": {"not": {}}}}),
    &json!({"a": 1}),
    &json!({"b": 1});
    "in_properties"
)]
#[test_case(
    &json!({"items": [{"$ref": "document.json#/definitions/any"}, {"$ref": "document.json#/definitions/none"}]}),
    &json!({"items": [{}, {"not": {}}]}),
    &json!([1]),
    &json!([1, 2]);
    "in_an_array"
)]
#[test_case(
    &json!({"items": {"$ref": "document.json#/definitions/none"}}),
    &json!({"items": {"not": {}}}),
    &json!([]),
    &json!([1]);
    "in_items"
)]
#[test_case(
    &json!({"items": {"$schema": "http://json-schema.org/draft-07/schema#", "$ref": "document.json#/definitions/none"}}),
    &json!({"items": {"not": {}}}),
    &json!([]),
    &json!([1]);
    "behind_a_reference_of_a_later_draft"
)]
#[test_case(
    &json!({"additionalProperties": {"$ref": "document.json#/definitions/none"}, "properties": {"a": {}}}),
    &json!({"additionalProperties": false, "properties": {"a": {}}}),
    &json!({"a": 1}),
    &json!({"b": 1});
    "in_additional_properties"
)]
fn test_dereference_boolean_schema_in_draft4(
    schema: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let documents = json!({
        "document.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"any": true, "none": false}
        }
    });
    let draft4 = |schema: &Value| {
        let mut schema = schema.clone();
        schema["$schema"] = json!("http://json-schema.org/draft-04/schema#");
        schema
    };
    assert_dereferences(
        &draft4(schema),
        &documents,
        &draft4(expected),
        valid,
        invalid,
    );
}

// `r.json` is below an unknown keyword, so it is found only through a reference that leads there
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {
                "$ref": "document.json#/definitions/b",
                "properties": {
                    "q": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}}
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/a/properties/q"},
            "d": {"$ref": "#/definitions/b", "properties": {"r": {"$ref": "#/unknown/r"}}}
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"type": "string"}}
    }),
    &json!({"definitions": {"b": {}, "c": {"$ref": "r.json"}}}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {},
            "b": {},
            "c": {"type": "object", "properties": {"next": {"$ref": "#/definitions/a/properties/q"}}},
            "d": {}
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"type": "string"}}
    });
    "resource_missing_from_output"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {"$ref": "r.json", "properties": {"q": {}}},
            "d": {
                "unknown": {"u": {"$ref": "document.json", "properties": {"r": {"$id": "r.json"}}}},
                "properties": {"u": {"$ref": "#/definitions/d/unknown/u"}}
            }
        },
        "properties": {"p": {"type": "string"}}
    }),
    &json!({
        "$ref": "root.json#/definitions/a/properties",
        "properties": {"x": {"properties": {"u": {"$ref": "root.json#/definitions/d/unknown/u"}}}},
        "definitions": {"self": {"$ref": "#"}}
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {"$id": "r.json"},
            "d": {
                "unknown": {"u": {"$ref": "document.json", "properties": {"r": {"$id": "r.json"}}}},
                "properties": {
                    "u": {
                        "q": {},
                        "definitions": {"self": {"$ref": "https://example.com/document.json#"}}
                    }
                }
            }
        },
        "properties": {"p": {"type": "string"}}
    });
    "resource_below_reference_from_document"
)]
fn test_dereference_document_that_refers_to_the_root(
    schema: &Value,
    document: &Value,
    expected: &Value,
) {
    let documents = Documents(json!({"document.json": document}));
    let options = jsonschema::options().with_retriever(documents);
    let dereferenced = options.dereference(schema).expect("dereferences");
    assert_eq!(&dereferenced, expected);
    let validator = options.build(&dereferenced).expect("schema builds");
    assert!(validator.is_valid(&json!({"p": ""})));
    assert!(!validator.is_valid(&json!({"p": 1})));
}

#[test_case(
    &json!({"properties": {"a": {"$ref": "library.json#/$defs/start"}}}),
    &json!({
        "library.json": {
            "$defs": {
                "start": {"$ref": "outer.json#/$defs/node"},
                "outer": {
                    "$id": "outer.json",
                    "$dynamicAnchor": "value",
                    "maxLength": 2,
                    "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
                }
            }
        },
        "inner.json": {
            "$dynamicAnchor": "value",
            "maxLength": 1,
            "$defs": {
                "node": {
                    "properties": {
                        "value": {"$dynamicRef": "#value"},
                        "next": {"$ref": "#/$defs/node"}
                    }
                }
            }
        }
    }),
    &json!({"properties": {"a": {"$ref": "library.json#/$defs/start"}}}),
    &json!({"a": {"next": {"value": "ab"}}}),
    &json!({"a": {"next": {"value": "abc"}}});
    "circular_reference_from_resource_embedded_in_another_document"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {"$ref": "tree.json#/$defs/start"},
            "b": {"$ref": "node.json#/$defs/item"}
        }
    }),
    &json!({
        "tree.json": {
            "$dynamicAnchor": "node",
            "$ref": "root.json",
            "$defs": {"start": {"$ref": "node.json"}}
        },
        "node.json": {
            "$dynamicAnchor": "node",
            "properties": {"b": {"$dynamicRef": "#node"}, "c": false},
            "$defs": {"item": {"properties": {"a": {"$dynamicRef": "#node"}}}}
        }
    }),
    &json!({
        "properties": {
            "a": {"$ref": "tree.json#/$defs/start"},
            "b": {"$ref": "node.json#/$defs/item"}
        }
    }),
    &json!({"a": {"b": {"b": {"a": {"c": 1}}}}}),
    &json!({"a": {"c": 1}});
    "dynamic_reference_reached_in_two_dynamic_scopes"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "first.json#/$defs/start"}},
        "$defs": {
            "embedded": {
                "$id": "embedded.json",
                "$recursiveAnchor": true,
                "maxLength": 2,
                "$defs": {"node": {"properties": {"a": {"$ref": "second.json#/$defs/node"}}}}
            }
        }
    }),
    &json!({
        "first.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {
                "start": {"properties": {"a": {"$ref": "embedded.json#/$defs/node"}}},
                "any": {"properties": {"self": {"$recursiveRef": "#"}}}
            }
        },
        "second.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "$defs": {
                "node": {
                    "properties": {
                        "any": {"$ref": "first.json#/$defs/any"},
                        "value": {"$recursiveRef": "#"}
                    }
                }
            }
        }
    }),
    &json!({
        "$defs": {
            "embedded": {
                "$defs": {
                    "node": {
                        "properties": {
                            "a": {
                                "properties": {
                                    "any": {
                                        "properties": {
                                            "self": {"$ref": "https://example.com/first.json#"}
                                        }
                                    },
                                    "value": {"$recursiveRef": "#"}
                                }
                            }
                        }
                    }
                },
                "$id": "embedded.json",
                "$recursiveAnchor": true,
                "maxLength": 2
            }
        },
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {"a": {"$ref": "first.json#/$defs/start"}}
    }),
    &json!({"a": {"a": {"a": {"value": "ab"}}}}),
    &json!({"a": {"a": {"a": {"value": "abc"}}}});
    "circular_reference_in_copy_of_resource"
)]
#[test_case(
    &json!({
        "properties": {"a": {"$ref": "list.json"}},
        "$defs": {
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "value": {
                        "$dynamicAnchor": "value",
                        "properties": {"b": false, "tree": {"$ref": "#"}}
                    },
                    "node": {"$ref": "node.json"}
                }
            }
        }
    }),
    &json!({
        "node.json": {
            "$dynamicAnchor": "value",
            "properties": {"value": {"$dynamicRef": "#value"}}
        },
        "list.json": {
            "properties": {"next": {"$ref": "#"}, "node": {"$ref": "tree.json#/$defs/node"}}
        }
    }),
    &json!({
        "$defs": {
            "tree": {
                "$defs": {
                    "node": {
                        "allOf": [
                            {
                                "$dynamicAnchor": "value",
                                "$id": "https://example.com/node.json",
                                "properties": {"value": {"$dynamicRef": "#value"}}
                            }
                        ]
                    },
                    "value": {
                        "$dynamicAnchor": "value",
                        "properties": {
                            "b": false,
                            "tree": {
                                "$defs": {
                                    "node": {
                                        "allOf": [
                                            {
                                                "$dynamicAnchor": "value",
                                                "$id": "https://example.com/node.json",
                                                "properties": {"value": {"$dynamicRef": "#value"}}
                                            }
                                        ]
                                    },
                                    "value": {"properties": {"b": false, "tree": {"$ref": "#"}}}
                                },
                                "$id": "tree.json"
                            }
                        }
                    }
                },
                "$id": "tree.json"
            }
        },
        "properties": {"a": {"$ref": "list.json"}}
    }),
    &json!({"a": {"next": {"node": {"value": {}}}}}),
    &json!({"a": {"next": {"node": {"value": {"b": 0}}}}});
    "circular_reference_to_document_in_place_of_embedded_schema"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"q": {"type": "string"}}
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "inner.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"value": {"$dynamicAnchor": "value"}},
            "properties": {
                "value": {"$dynamicRef": "#value"},
                "next": {"$ref": "#"}
            }
        },
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "value": {"$dynamicAnchor": "value", "maxLength": 2},
                "node": {
                    "$ref": "inner.json",
                    "properties": {
                        "q": {
                            "$dynamicRef": "q.json"
                        }
                    }
                }
            }
        },
        "q.json": {"properties": {"q": {"$ref": "root.json#/definitions/a/properties/q"}}}
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"q": {"type": "string"}}
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"p": {"next": {"value": "ab"}}}),
    &json!({"p": {"next": {"value": "abc"}}});
    "dynamic_reference_from_document_to_reference_below_an_overridden_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"q": {"type": "string"}}
            },
            "b": {}
        },
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "node": {
                    "$dynamicAnchor": "node",
                    "properties": {
                        "leaf": {
                            "$ref": "leaf.json#/$defs/start"
                        },
                        "q": {
                            "$ref": "root.json#/definitions/a/properties/q"
                        }
                    }
                },
                "leaf": {
                    "$id": "leaf.json",
                    "$defs": {
                        "node": {
                            "$dynamicAnchor": "node"
                        },
                        "start": {
                            "properties": {
                                "node": {
                                    "$dynamicRef": "#node"
                                }
                            }
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "a": {
                "$ref": "#/definitions/b",
                "properties": {"q": {"type": "string"}}
            },
            "b": {}
        },
        "properties": {
            "p": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "properties": {
                    "leaf": {
                        "properties": {
                            "node": {
                                "$ref": "https://example.com/outer.json#node"
                            }
                        }
                    },
                    "q": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "type": "string"
                    }
                }
            }
        }
    }),
    &json!({"p": {"leaf": {"node": {"q": ""}}}}),
    &json!({"p": {"leaf": {"node": {"q": 1}}}});
    "circular_dynamic_reference_to_reference_below_an_overridden_keyword"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {
                "$ref": "document.json#/definitions/b",
                "properties": {
                    "q": {
                        "type": "object",
                        "properties": {
                            "next": {
                                "$ref": "#/definitions/a/properties/q"
                            }
                        }
                    }
                }
            },
            "b": {},
            "c": {"$ref": "#/definitions/a/properties/q"},
            "d": {
                "$ref": "#/definitions/b",
                "properties": {"r": {"$ref": "#/unknown/r"}}
            }
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({
        "document.json": {"definitions": {"b": {}, "c": {"$ref": "r.json"}}},
        "outer.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$dynamicAnchor": "value",
            "maxLength": 2,
            "$defs": {"node": {"$ref": "inner.json#/$defs/node"}}
        },
        "inner.json": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$dynamicAnchor": "value",
            "$defs": {
                "node": {
                    "properties": {
                        "next": {
                            "$ref": "#/$defs/node"
                        },
                        "value": {
                            "$dynamicRef": "#value"
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.com/root.json",
        "definitions": {
            "a": {},
            "b": {},
            "c": {
                "properties": {
                    "next": {
                        "$ref": "#/definitions/a/properties/q"
                    }
                },
                "type": "object"
            },
            "d": {}
        },
        "unknown": {"r": {"$id": "r.json"}},
        "properties": {"p": {"$ref": "outer.json#/$defs/node"}}
    }),
    &json!({"p": {"next": {"value": "ab"}}}),
    &json!({"p": {"next": {"value": "abc"}}});
    "overridden_keyword_that_leads_to_a_missing_resource"
)]
#[test_case(
    &json!({
        "$dynamicAnchor": "other",
        "$defs": {
            "r": {
                "$id": "r.json",
                "$dynamicAnchor": "value",
                "$defs": {
                    "a": {
                        "$id": "a.json",
                        "$dynamicAnchor": "other",
                        "$defs": {
                            "value": {"$dynamicAnchor": "value", "type": "string"},
                            "node": {"properties": {"value": {"$dynamicRef": "#value"}}}
                        },
                        "properties": {"other": {"$dynamicRef": "#other"}}
                    }
                }
            }
        },
        "properties": {"p": {"$ref": "d.json#/$defs/x"}}
    }),
    &json!({
        "d.json": {
            "$defs": {
                "x": {
                    "properties": {
                        "q": {"$ref": "root.json#/$defs/r/$defs/a/$defs/node"}
                    }
                }
            }
        }
    }),
    &json!({
        "$defs": {
            "r": {
                "$defs": {
                    "a": {
                        "$defs": {
                            "node": {"properties": {"value": {"$dynamicRef": "#value"}}},
                            "value": {"$dynamicAnchor": "value", "type": "string"}
                        },
                        "$dynamicAnchor": "other",
                        "$id": "a.json",
                        "properties": {"other": {"$dynamicRef": "#other"}}
                    }
                },
                "$dynamicAnchor": "value",
                "$id": "r.json"
            }
        },
        "$dynamicAnchor": "other",
        "properties": {"p": {"$ref": "d.json#/$defs/x"}}
    }),
    &json!({"p": {"q": {"value": ""}}}),
    &json!({"p": {"q": {"value": 1}}});
    "reference_that_stays_to_schema_with_dynamic_reference"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {
            "a": {"$ref": "#/definitions/overriding/properties/node"},
            "b": {"$ref": "document.json#/$defs/tree/properties/node"}
        },
        "definitions": {
            "overriding": {
                "$ref": "document.json",
                "properties": {
                    "node": {
                        "type": "object",
                        "properties": {
                            "next": {"$ref": "#/definitions/overriding/properties/node"}
                        }
                    },
                    "other": {"$ref": "other.json"}
                }
            }
        }
    }),
    &json!({
        "document.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {
                "tree": {
                    "$id": "tree.json",
                    "$recursiveAnchor": true,
                    "maxProperties": 1,
                    "properties": {"node": {"$ref": "#/$defs/node"}},
                    "$defs": {"node": {"properties": {"value": {"$recursiveRef": "#"}}}}
                }
            }
        },
        "other.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "overriding": {
                "$ref": "document.json",
                "properties": {
                    "node": {
                        "properties": {
                            "next": {"$ref": "#/definitions/overriding/properties/node"}
                        },
                        "type": "object"
                    },
                    "other": {"$ref": "other.json"}
                }
            }
        },
        "properties": {
            "a": {
                "properties": {
                    "next": {"$ref": "#/definitions/overriding/properties/node"}
                },
                "type": "object"
            },
            "b": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "properties": {
                    "value": {
                        "$defs": {
                            "node": {"properties": {"value": {"$recursiveRef": "#"}}}
                        },
                        "$id": "tree.json",
                        "$recursiveAnchor": true,
                        "maxProperties": 1,
                        "properties": {"node": {"$ref": "#/$defs/node"}}
                    }
                }
            }
        }
    }),
    &json!({"a": {"next": {}}, "b": {"value": {"node": {}}}}),
    &json!({"b": {"value": {"node": 1, "x": 1}}});
    "unrelated_document_below_an_overridden_keyword"
)]
#[test_case(
    &json!({
        "properties": {
            "outer": {"$ref": "outer.json#/$defs/node"},
            "node": {"$ref": "inner.json#/$defs/node"}
        },
        "$defs": {
            "inner": {
                "$id": "inner.json",
                "properties": {"root": {"$ref": "root.json"}},
                "$defs": {
                    "node": {"properties": {"value": {"$dynamicRef": "#value"}}},
                    "value": {"$dynamicAnchor": "value", "type": "string"}
                }
            }
        }
    }),
    &json!({
        "outer.json": {
            "$defs": {
                "value": {"$dynamicAnchor": "value", "type": "integer"},
                "node": {"properties": {"root": {"$ref": "root.json"}}}
            }
        }
    }),
    &json!({
        "$defs": {
            "inner": {
                "$defs": {
                    "node": {"properties": {"value": {"$dynamicRef": "#value"}}},
                    "value": {"$dynamicAnchor": "value", "type": "string"}
                },
                "$id": "inner.json",
                "properties": {
                    "root": {
                        "$defs": {
                            "inner": {
                                "$defs": {
                                    "node": {
                                        "properties": {
                                            "value": {"$dynamicRef": "#value"}
                                        }
                                    },
                                    "value": {"type": "string"}
                                },
                                "$id": "inner.json",
                                "properties": {"root": {"$ref": "root.json"}}
                            }
                        },
                        "properties": {
                            "node": {
                                "$ref": "https://example.com/inner.json#/$defs/node"
                            },
                            "outer": {
                                "$ref": "https://example.com/outer.json#/$defs/node"
                            }
                        }
                    }
                }
            }
        },
        "properties": {
            "node": {"$ref": "inner.json#/$defs/node"},
            "outer": {"$ref": "outer.json#/$defs/node"}
        }
    }),
    &json!({"outer": {"root": {"node": {"value": 1}}}, "node": {"value": "a"}}),
    &json!({"outer": {"root": {"node": {"value": "a"}}}});
    "circular_reference_in_two_dynamic_scopes"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"a": {"$ref": "document.json#/$defs/resource/properties/item"}},
        "definitions": {
            "root": {"$ref": "#"},
            "overriding": {
                "$ref": "document.json#/$defs/resource",
                "properties": {"name": {"properties": {"next": {"$ref": "#"}}}}
            }
        }
    }),
    &json!({
        "document.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {
                "resource": {
                    "$id": "resource.json",
                    "$recursiveAnchor": true,
                    "maxProperties": 1,
                    "properties": {
                        "item": {
                            "properties": {
                                "name": {
                                    "$ref": "root.json#/definitions/overriding/properties/name"
                                }
                            },
                            "$recursiveRef": "#"
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "overriding": {
                "$ref": "document.json#/$defs/resource",
                "properties": {"name": {"properties": {"next": {"$ref": "#"}}}}
            },
            "root": {"$ref": "#"}
        },
        "properties": {"a": {"$ref": "document.json#/$defs/resource/properties/item"}}
    }),
    &json!({"a": {"name": {"next": {}}}}),
    &json!({"a": {"name": {}, "b": 1}});
    "document_and_copy_of_its_resource"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {
                "$ref": "document.json#/$defs/outer/properties/inner/$defs/node/properties/next"
            }
        },
        "definitions": {
            "root": {"$ref": "#"},
            "draft7": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "definitions": {
                    "overriding": {
                        "$ref": "#/definitions",
                        "properties": {"p": {"type": "object"}}
                    }
                }
            }
        }
    }),
    &json!({
        "document.json": {
            "$defs": {
                "outer": {
                    "properties": {
                        "inner": {
                            "$id": "inner.json",
                            "$defs": {
                                "node": {
                                    "$dynamicAnchor": "node",
                                    "properties": {
                                        "next": {"$ref": "document.json#node"}
                                    }
                                }
                            }
                        }
                    }
                },
                "node": {
                    "$dynamicAnchor": "node",
                    "type": "object",
                    "properties": {"value": {"$dynamicRef": "#node"}},
                    "$ref": "root.json#/definitions/draft7/definitions/overriding/properties"
                }
            }
        }
    }),
    &json!({
        "definitions": {
            "draft7": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "definitions": {
                    "overriding": {
                        "$ref": "#/definitions",
                        "properties": {"p": {"type": "object"}}
                    }
                }
            },
            "root": {"$ref": "#"}
        },
        "properties": {
            "a": {
                "$ref": "document.json#/$defs/outer/properties/inner/$defs/node/properties/next"
            }
        }
    }),
    &json!({"a": {"value": {}}}),
    &json!({"a": 1});
    "document_with_reference_below_an_overridden_keyword"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {"$ref": "c.json#/$defs/outer/properties/inner/definitions/node"}
        }
    }),
    &json!({
        "c.json": {
            "$dynamicAnchor": "node",
            "properties": {"b": {"properties": {"value": {"$dynamicRef": "#node"}}}},
            "$defs": {
                "outer": {
                    "properties": {
                        "inner": {
                            "$id": "inner.json",
                            "properties": {"q": {}},
                            "definitions": {
                                "node": {
                                    "properties": {"next": {"$ref": "b.json#node"}}
                                }
                            }
                        }
                    }
                }
            }
        },
        "b.json": {
            "$defs": {
                "first": {
                    "data": {},
                    "$ref": "a.json#/definitions/overriding/properties/b/items"
                },
                "node": {
                    "$dynamicAnchor": "node",
                    "type": "object",
                    "properties": {"root": {"$dynamicRef": "a.json"}}
                }
            }
        },
        "a.json": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "a.json",
            "definitions": {
                "overriding": {
                    "properties": {
                        "b": {
                            "$ref": "c.json#/properties/b",
                            "items": {"$ref": "inner.json#/properties"}
                        }
                    }
                }
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "properties": {
                    "next": {
                        "properties": {
                            "root": {
                                "$id": "a.json",
                                "$schema": "http://json-schema.org/draft-07/schema#",
                                "definitions": {
                                    "overriding": {
                                        "properties": {
                                            "b": {
                                                "$schema": "https://json-schema.org/draft/2020-12/schema",
                                                "properties": {
                                                    "value": {
                                                        "$ref": "https://example.com/b.json#node"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "type": "object"
                    }
                }
            }
        }
    }),
    &json!({"a": {"next": {}}}),
    &json!({"a": {"next": 1}});
    "overridden_keyword_with_reference_to_a_missing_resource"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"extra": false, "node": {"$ref": "tree.json#/properties/node"}},
        "definitions": {
            "overriding": {
                "$ref": "#/definitions/overriding/properties/node",
                "properties": {"node": {"properties": {"node": {"$ref": "#"}}}}
            },
            "recursive": {
                "$ref": "#/definitions/recursive/properties/resource/properties/value",
                "properties": {
                    "library": {"$ref": "library.json#/missing"},
                    "resource": {
                        "$schema": "https://json-schema.org/draft/2019-09/schema",
                        "$id": "resource.json",
                        "$recursiveAnchor": true,
                        "properties": {"value": {"$recursiveRef": "#"}}
                    }
                }
            }
        }
    }),
    &json!({
        "library.json": {"definitions": {"leaf": {"$id": "leaf.json"}}},
        "tree.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "properties": {
                "node": {"$ref": "root.json#/definitions/overriding/properties/node"}
            },
            "$defs": {"leaf": {"$ref": "leaf.json"}}
        }
    }),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "overriding": {
                "$ref": "#/definitions/overriding/properties/node",
                "properties": {"node": {"properties": {"node": {"$ref": "#"}}}}
            },
            "recursive": {
                "$ref": "#/definitions/recursive/properties/resource/properties/value",
                "properties": {
                    "library": {"$ref": "library.json#/missing"},
                    "resource": {
                        "$id": "resource.json",
                        "$recursiveAnchor": true,
                        "$schema": "https://json-schema.org/draft/2019-09/schema",
                        "properties": {"value": {"$recursiveRef": "#"}}
                    }
                }
            }
        },
        "properties": {"extra": false, "node": {"$ref": "tree.json#/properties/node"}}
    }),
    &json!({"node": {"extra": 1}}),
    &json!({"node": {"node": {"extra": 1}}});
    "overridden_keyword_that_the_target_has_too"
)]
fn test_dereference_retrieved_documents(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_retriever(Documents(documents.clone()));
    assert_dereferences_with(&options, schema, expected, valid, invalid);
}

struct Documents(Value);

impl Retrieve for Documents {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        let name = uri.path().as_str().trim_start_matches('/');
        Ok(self.0.get(name).ok_or("unknown document")?.clone())
    }
}

// With the anchor of its original, a copy from another document would take over references.
#[test_case(
    "http://json-schema.org/draft-04/schema#", "definitions", "id", "#name",
    &json!({"id": "#name", "type": "object", "properties": {"next": {"$ref": "#name"}}});
    "draft4"
)]
#[test_case(
    "http://json-schema.org/draft-07/schema#", "definitions", "$id", "#name",
    &json!({"$id": "#name", "type": "object", "properties": {"next": {"$ref": "#name"}}});
    "draft7"
)]
#[test_case(
    "https://json-schema.org/draft/2019-09/schema", "$defs", "$anchor", "name",
    &json!({"type": "object", "properties": {"next": {"$ref": "#name"}}});
    "draft2019"
)]
#[test_case(
    "https://json-schema.org/draft/2020-12/schema", "$defs", "$anchor", "name",
    &json!({"type": "object", "properties": {"next": {"$ref": "#name"}}});
    "draft2020"
)]
fn test_dereference_drops_the_anchor_of_another_document(
    dialect: &str,
    definitions: &str,
    keyword: &str,
    anchor: &str,
    copy: &Value,
) {
    let node =
        json!({keyword: anchor, "type": "object", "properties": {"next": {"$ref": "#name"}}});
    assert_dereferences(
        &json!({
            "$schema": dialect,
            definitions: {"node": node},
            "properties": {
                "node": {"$ref": "#name"},
                "text": {"$ref": format!("types.json#/{definitions}/text")}
            }
        }),
        &json!({
            "types.json": {
                "$schema": dialect,
                definitions: {"text": {keyword: anchor, "type": "string"}}
            }
        }),
        &json!({
            "$schema": dialect,
            definitions: {
                "node": {keyword: anchor, "type": "object", "properties": {"next": copy}}
            },
            "properties": {"node": copy, "text": {"type": "string"}}
        }),
        &json!({"node": {"next": {"next": {}}}, "text": "a"}),
        &json!({"node": {"next": {"next": 1}}, "text": "a"}),
    );
}

#[test_case(
    &json!({
        "$defs": {"node": {"$dynamicAnchor": "name", "type": "object"}},
        "properties": {
            "node": {"$dynamicRef": "#name"},
            "other": {"$ref": "#name", "title": "Other"},
            "text": {"$ref": "types.json"}
        }
    }),
    &json!({"types.json": {"items": {"$anchor": "name", "type": "string"}}}),
    &json!({
        "$defs": {"node": {"$dynamicAnchor": "name", "type": "object"}},
        "properties": {
            "node": {"$dynamicRef": "#name"},
            "other": {"title": "Other", "type": "object"},
            "text": {"items": {"type": "string"}}
        }
    }),
    &json!({"node": {}}),
    &json!({"node": "a"});
    "dynamic_anchor"
)]
#[test_case(
    &json!({
        "$ref": "tree.json",
        "$defs": {
            "text": {"$anchor": "name", "type": "string"},
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "node": {
                        "$anchor": "name",
                        "type": "object",
                        "properties": {"next": {"$ref": "#name"}}
                    }
                },
                "properties": {"node": {"$ref": "#name"}, "text": {"$ref": "root.json#name"}}
            }
        }
    }),
    &json!({}),
    &json!({
        "allOf": [{
            "$id": "tree.json",
            "$defs": {
                "node": {
                    "$anchor": "name",
                    "type": "object",
                    "properties": {"next": {"type": "object", "properties": {"next": {"$ref": "#name"}}}}
                }
            },
            "properties": {
                "node": {"type": "object", "properties": {"next": {"$ref": "#name"}}},
                "text": {"type": "string"}
            }
        }],
        "$defs": {
            "text": {"$anchor": "name", "type": "string"},
            "tree": {
                "$id": "tree.json",
                "$defs": {
                    "node": {
                        "$anchor": "name",
                        "type": "object",
                        "properties": {"next": {"type": "object", "properties": {"next": {"$ref": "#name"}}}}
                    }
                },
                "properties": {
                    "node": {"type": "object", "properties": {"next": {"$ref": "#name"}}},
                    "text": {"type": "string"}
                }
            }
        }
    }),
    &json!({"node": {"next": {"next": {}}}, "text": "a"}),
    &json!({"node": {"next": {"next": 1}}, "text": "a"});
    "resource_in_schema"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {
            "any": {},
            "list": {
                "$ref": "#/definitions/any",
                "items": {"$id": "#name", "type": "array", "items": {"$ref": "#name"}}
            }
        },
        "properties": {"list": {"$ref": "#name"}}
    }),
    &json!({}),
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"any": {}, "list": {}},
        "properties": {"list": {"$id": "#name", "type": "array", "items": {"$ref": "#name"}}}
    }),
    &json!({"list": [[]]}),
    &json!({"list": [[1]]});
    "below_keyword_beside_draft7_reference"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$ref": "#/$defs/holder",
        "$defs": {
            "holder": {"$recursiveAnchor": true, "properties": {"tree": {"$ref": "tree.json"}}}
        }
    }),
    &json!({
        "tree.json": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/tree.json",
            "$recursiveAnchor": true,
            "properties": {"next": {"$recursiveRef": "#"}},
            "additionalProperties": false
        }
    }),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "properties": {
            "tree": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/tree.json",
                "$recursiveAnchor": true,
                "properties": {"next": {"$recursiveRef": "#"}},
                "additionalProperties": false
            }
        },
        "$defs": {
            "holder": {
                "$recursiveAnchor": true,
                "properties": {
                    "tree": {
                        "$schema": "https://json-schema.org/draft/2019-09/schema",
                        "$id": "https://example.com/tree.json",
                        "$recursiveAnchor": true,
                        "properties": {"next": {"$recursiveRef": "#"}},
                        "additionalProperties": false
                    }
                }
            }
        }
    }),
    &json!({"tree": {"next": {"next": {}}}}),
    &json!({"tree": {"next": {"tree": {}}}});
    "recursive_anchor"
)]
#[test_case(
    &json!({
        "$defs": {"node": {"$anchor": "name", "type": "object", "properties": {"next": {"$ref": "#name"}}}},
        "properties": {"node": {"$ref": "#name"}, "text": {"$ref": "types.json"}}
    }),
    &json!({"types.json": {"then": {"$defs": {"text": {"$anchor": "name", "type": "string"}}}}}),
    &json!({
        "$defs": {
            "node": {
                "$anchor": "name",
                "type": "object",
                "properties": {"next": {"type": "object", "properties": {"next": {"$ref": "#name"}}}}
            }
        },
        "properties": {
            "node": {"type": "object", "properties": {"next": {"$ref": "#name"}}},
            "text": {"then": {"$defs": {"text": {"type": "string"}}}}
        }
    }),
    &json!({"node": {"next": {"next": {}}}}),
    &json!({"node": {"next": {"next": 1}}});
    "then_without_if"
)]
fn test_dereference_anchor_of_a_copy(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    assert_dereferences(schema, documents, expected, valid, invalid);
}

// `title` beside a reference is only where that reference is
#[test_case(
    &json!({
        "$defs": {"node": {"$id": "node", "properties": {"next": {"$ref": "#"}}}},
        "properties": {"a": {"$ref": "node", "title": "A"}, "b": {"$ref": "node"}}
    }),
    &json!({}),
    &json!({
        "$defs": {
            "node": {
                "$id": "node",
                "properties": {"next": {"$id": "node", "properties": {"next": {"$ref": "#"}}}}
            }
        },
        "properties": {
            "a": {"title": "A", "allOf": [{"$id": "node", "properties": {"next": {"$ref": "#"}}}]},
            "b": {"$id": "node", "properties": {"next": {"$ref": "#"}}}
        }
    }),
    &json!({"a": {"next": {"next": {}}}, "b": {"next": {}}}),
    &[("/a", "A")];
    "circular_reference"
)]
#[test_case(
    &json!({
        "properties": {"a": {"$ref": "node.json"}, "b": {"$ref": "node.json", "title": "B"}}
    }),
    &json!({
        "node.json": {
            "$id": "https://example.com/node.json",
            "properties": {"next": {"$ref": "#"}}
        }
    }),
    &json!({
        "properties": {
            "a": {
                "$id": "https://example.com/node.json",
                "properties": {"next": {"$ref": "#"}}
            },
            "b": {
                "title": "B",
                "allOf": [{
                    "$id": "https://example.com/node.json",
                    "properties": {"next": {"$ref": "#"}}
                }]
            }
        }
    }),
    &json!({"a": {"next": {}}, "b": {"next": {"next": {}}}}),
    &[("/b", "B")];
    "document"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "node.json", "title": "A"}}}),
    &json!({"node.json": {"properties": {"next": {"$dynamicRef": "#"}}}}),
    &json!({
        "properties": {
            "a": {
                "title": "A",
                "allOf": [{
                    "$id": "https://example.com/node.json",
                    "properties": {"next": {"$dynamicRef": "#"}}
                }]
            }
        }
    }),
    &json!({"a": {"next": {"next": {}}}}),
    &[("/a", "A")];
    "dynamic_reference"
)]
#[test_case(
    &json!({
        "$defs": {
            "node": {
                "$id": "node",
                "$defs": {"other": {"$dynamicAnchor": "other"}},
                "properties": {"next": {"$dynamicRef": "#other", "$ref": "#"}}
            }
        },
        "properties": {"a": {"$ref": "node", "title": "A"}}
    }),
    &json!({}),
    &json!({
        "$defs": {
            "node": {
                "$id": "node",
                "$defs": {"other": {"$dynamicAnchor": "other"}},
                "properties": {
                    "next": {
                        "$dynamicRef": "#other",
                        "allOf": [{
                            "$id": "node",
                            "$defs": {"other": {}},
                            "properties": {"next": {"$dynamicRef": "#other", "$ref": "#"}}
                        }]
                    }
                }
            }
        },
        "properties": {
            "a": {
                "title": "A",
                "allOf": [{
                    "$id": "node",
                    "$defs": {"other": {"$dynamicAnchor": "other"}},
                    "properties": {"next": {"$dynamicRef": "#other", "$ref": "#"}}
                }]
            }
        }
    }),
    &json!({"a": {"next": {"next": {}}}}),
    &[("/a", "A")];
    "circular_reference_beside_dynamic_reference"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {
            "node": {
                "$id": "node",
                "$recursiveAnchor": true,
                "properties": {"next": {"$recursiveRef": "#"}}
            }
        },
        "properties": {"a": {"$ref": "node", "title": "A"}}
    }),
    &json!({}),
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {
            "node": {
                "$id": "node",
                "$recursiveAnchor": true,
                "properties": {"next": {"$recursiveRef": "#"}}
            }
        },
        "properties": {
            "a": {
                "title": "A",
                "allOf": [{
                    "$id": "node",
                    "$recursiveAnchor": true,
                    "properties": {"next": {"$recursiveRef": "#"}}
                }]
            }
        }
    }),
    &json!({"a": {"next": {"next": {}}}}),
    &[("/a", "A")];
    "recursive_reference"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {"$ref": "types.json#/$defs/list"},
            "b": {"$ref": "item.json", "title": "B"}
        }
    }),
    &json!({
        "item.json": {"$id": "https://example.com/item.json", "type": "object"},
        "types.json": {
            "$defs": {
                "list": {
                    "properties": {
                        "item": {"$ref": "item.json"},
                        "next": {"$ref": "#/$defs/list"}
                    }
                }
            }
        }
    }),
    &json!({
        "properties": {
            "a": {
                "properties": {
                    "item": {"$id": "https://example.com/item.json", "type": "object"},
                    "next": {"$ref": "https://example.com/types.json#/$defs/list"}
                }
            },
            "b": {
                "title": "B",
                "allOf": [{"$id": "https://example.com/item.json", "type": "object"}]
            }
        }
    }),
    &json!({"a": {"next": {"item": {}}}, "b": {}}),
    &[("/b", "B")];
    "reference_in_another_document"
)]
#[test_case(
    &json!({
        "$defs": {
            "item": {"$id": "item", "type": "object"},
            "list": {
                "$id": "list",
                "properties": {"item": {"$ref": "item"}, "next": {"$ref": "root.json#/$defs/list"}}
            }
        },
        "properties": {
            "a": {"$ref": "list", "title": "A"},
            "b": {"$ref": "item", "title": "B"}
        }
    }),
    &json!({}),
    &json!({
        "$defs": {
            "item": {"$id": "item", "type": "object"},
            "list": {
                "$id": "list",
                "properties": {
                    "item": {"$id": "item", "type": "object"},
                    "next": {
                        "$id": "list",
                        "properties": {
                            "item": {"$id": "item", "type": "object"},
                            "next": {"$ref": "root.json#/$defs/list"}
                        }
                    }
                }
            }
        },
        "properties": {
            "a": {
                "$id": "list",
                "properties": {
                    "item": {"$id": "item", "type": "object"},
                    "next": {"$ref": "root.json#/$defs/list"}
                },
                "title": "A"
            },
            "b": {"$id": "item", "type": "object", "title": "B"}
        }
    }),
    &json!({"a": {"item": {}, "next": {"item": {}, "next": {}}}, "b": {}}),
    &[("/a", "A"), ("/b", "B")];
    "pointer_to_a_definition"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/node.json",
        "properties": {"a": {"$ref": "#", "title": "A"}, "b": {"$ref": "#"}}
    }),
    &json!({}),
    &json!({
        "$id": "https://example.com/node.json",
        "properties": {
            "a": {
                "$id": "https://example.com/node.json",
                "properties": {"a": {"$ref": "#", "title": "A"}, "b": {"$ref": "#"}},
                "title": "A"
            },
            "b": {
                "$id": "https://example.com/node.json",
                "properties": {"a": {"$ref": "#", "title": "A"}, "b": {"$ref": "#"}}
            }
        }
    }),
    &json!({"a": {"b": {"b": {}}}, "b": {"a": {}}}),
    &[("/a", "A"), ("/b/a", "A")];
    "root"
)]
fn test_dereference_title_beside_reference(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    instance: &Value,
    titles: &[(&str, &str)],
) {
    let registry = registry_with(documents);
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_registry(&registry);
    let dereferenced = options.dereference(schema).expect("dereferences");
    assert_eq!(&dereferenced, expected);
    for schema in [schema, &dereferenced] {
        let evaluation = options
            .build(schema)
            .expect("schema builds")
            .evaluate(instance);
        let mut actual: Vec<_> = evaluation
            .iter_annotations()
            .filter_map(|entry| {
                let title = entry.annotations.value().get("title")?.as_str()?;
                Some((entry.instance_location.as_str(), title))
            })
            .collect();
        actual.sort_unstable();
        assert_eq!(actual, titles);
    }
}

fn registry_with(documents: &Value) -> Registry<'_> {
    let documents = documents.as_object().expect("documents by name");
    Registry::new()
        .extend(
            documents
                .iter()
                .map(|(name, document)| (format!("https://example.com/{name}"), document)),
        )
        .expect("resources should be accepted")
        .prepare()
        .expect("registry build failed")
}

fn assert_dereferences(
    schema: &Value,
    documents: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let registry = registry_with(documents);
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_registry(&registry);
    assert_dereferences_with(&options, schema, expected, valid, invalid);
}

fn assert_dereferences_with(
    options: &ValidationOptions<'_>,
    schema: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let dereferenced = options.dereference(schema).expect("dereferences");
    assert_eq!(&dereferenced, expected);
    for schema in [schema, &dereferenced] {
        let validator = options.build(schema).expect("schema builds");
        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[hegel::test(test_cases = 5_000)]
fn dereferenced_schema_accepts_the_same_values(tc: hegel::TestCase) {
    let (schema, other) = documents::draw_documents(&tc);
    let documents = json!({"other.json": other});
    let registry = registry_with(&documents);
    let options = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .with_registry(&registry)
        .offline();
    let original = options.build(&schema).expect("the schema builds");
    let output = match options.dereference(&schema) {
        Ok(output) => output,
        Err(
            ReferencingError::DereferencedSchemaTooLarge { .. }
            | ReferencingError::DereferencedSchemaTooDeep { .. },
        ) => tc.reject(),
        Err(error) => panic!("{error}\n{schema}\n{documents}"),
    };
    let dereferenced = options
        .build(&output)
        .unwrap_or_else(|error| panic!("{error}\n{schema}\n{documents}\n{output}"));
    for _ in 0..4 {
        let instance = documents::draw_instance(&tc, 3);
        assert_eq!(
            original.is_valid(&instance),
            dereferenced.is_valid(&instance),
            "{schema}\n{documents}\n{output}\n{instance}"
        );
    }
}

#[cfg(all(feature = "resolve-async", not(target_arch = "wasm32")))]
mod async_tests {
    use super::*;

    #[tokio::test]
    async fn test_async_dereference_no_external_refs() {
        let schema = json!({"type": "integer", "minimum": 0});
        let result = jsonschema::async_dereference(&schema)
            .await
            .expect("async dereference failed");
        assert_eq!(result, schema);
    }

    #[tokio::test]
    async fn test_async_dereference_with_registry() {
        // Dereferences through a caller-supplied registry.
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": ADDR_URI
        });
        let registry = registry_with_address();
        let result = jsonschema::async_options()
            .with_registry(&registry)
            .dereference(&schema)
            .await
            .expect("async dereference failed");
        assert_eq!(
            result,
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": ADDR_URI,
                "type": "object",
                "properties": {
                    "street": {"type": "string"},
                    "city": {"type": "string"}
                },
                "required": ["street", "city"]
            })
        );
    }

    #[tokio::test]
    async fn test_async_dereference_without_registry() {
        // Exercises the build_registry_async path in dereference_with_options_async
        let schema = json!({
            "$defs": {
                "tag": {"type": "string"}
            },
            "properties": {
                "name": {"$ref": "#/$defs/tag"}
            }
        });
        let result = jsonschema::async_dereference(&schema)
            .await
            .expect("async dereference failed");
        assert_eq!(
            result,
            json!({
                "$defs": {"tag": {"type": "string"}},
                "properties": {"name": {"type": "string"}}
            })
        );
    }

    #[tokio::test]
    async fn test_async_dereference_unresolvable_ref() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "https://example.com/does-not-exist.json"
        });
        let result = jsonschema::async_dereference(&schema).await;
        assert!(
            matches!(result, Err(ReferencingError::Unretrievable { .. })),
            "expected Unretrievable, got: {result:?}"
        );
    }
}

#[test_case(
    "https://example.com/openapi.json#/components/schemas/User",
    &json!({"type": "object", "properties": {"name": {"type": "string"}}});
    "pointer into the document"
)]
#[test_case(
    "https://example.com/openapi.json#name",
    &json!({"type": "string"});
    "anchor of a schema object"
)]
#[test_case(
    "https://example.com/pet",
    &json!({"$id": "https://example.com/pet", "type": "object", "properties": {"name": {"type": "string"}}});
    "id of a schema object"
)]
fn test_dereference_inlines_openapi_schema_objects(reference: &str, expected: &Value) {
    let document = json!({
        "openapi": "3.1.0",
        "components": {"schemas": {
            "Name": {"$anchor": "name", "type": "string"},
            "User": {"type": "object", "properties": {"name": {"$ref": "#name"}}},
            "Pet": {"$id": "https://example.com/pet", "type": "object", "properties": {"name": {"$ref": "openapi.json#name"}}}
        }}
    });
    let registry = Registry::new()
        .add(
            "https://example.com/openapi.json",
            OpenApi::document(&document),
        )
        .expect("document should be accepted")
        .prepare()
        .expect("registry build failed");
    let dereferenced = jsonschema::options()
        .with_registry(&registry)
        .dereference(&json!({"$ref": reference}))
        .expect("dereferences");
    assert_eq!(&dereferenced, expected);
}
