"""Render a serialized FileDescriptorProto (.desc) as readable proto3 source.

Usage:
    python3 -I tools/proto/descriptor_to_proto.py <file.desc> [out.proto]

Only the constructs used by protoc-generated C# code are handled: messages
(nested), enums, oneofs, maps, repeated/optional fields and services.
"""

import sys

from google.protobuf import descriptor_pb2

FDP = descriptor_pb2.FieldDescriptorProto

SCALARS = {
    FDP.TYPE_DOUBLE: "double",
    FDP.TYPE_FLOAT: "float",
    FDP.TYPE_INT64: "int64",
    FDP.TYPE_UINT64: "uint64",
    FDP.TYPE_INT32: "int32",
    FDP.TYPE_FIXED64: "fixed64",
    FDP.TYPE_FIXED32: "fixed32",
    FDP.TYPE_BOOL: "bool",
    FDP.TYPE_STRING: "string",
    FDP.TYPE_BYTES: "bytes",
    FDP.TYPE_UINT32: "uint32",
    FDP.TYPE_SFIXED32: "sfixed32",
    FDP.TYPE_SFIXED64: "sfixed64",
    FDP.TYPE_SINT32: "sint32",
    FDP.TYPE_SINT64: "sint64",
}


def type_name(field, package):
    if field.type in SCALARS:
        return SCALARS[field.type]
    name = field.type_name
    prefix = "." + package + "." if package else "."
    return name[len(prefix):] if name.startswith(prefix) else name.lstrip(".")


def render_enum(enum, indent, out):
    pad = "  " * indent
    out.append(f"{pad}enum {enum.name} {{")
    for value in enum.value:
        out.append(f"{pad}  {value.name} = {value.number};")
    out.append(f"{pad}}}")


def render_message(msg, indent, package, out):
    pad = "  " * indent
    out.append(f"{pad}message {msg.name} {{")
    map_entries = {n.name: n for n in msg.nested_type if n.options.map_entry}
    for nested in msg.nested_type:
        if not nested.options.map_entry:
            render_message(nested, indent + 1, package, out)
    for enum in msg.enum_type:
        render_enum(enum, indent + 1, out)

    oneof_fields = {}
    plain = []
    for field in msg.field:
        if field.HasField("oneof_index") and not field.proto3_optional:
            oneof_fields.setdefault(field.oneof_index, []).append(field)
        else:
            plain.append(field)

    def field_line(field, inner_pad):
        tname = type_name(field, package)
        short = tname.rsplit(".", 1)[-1]
        if field.label == FDP.LABEL_REPEATED and short in map_entries:
            entry = map_entries[short]
            key = type_name(entry.field[0], package)
            value = type_name(entry.field[1], package)
            return f"{inner_pad}map<{key}, {value}> {field.name} = {field.number};"
        label = ""
        if field.label == FDP.LABEL_REPEATED:
            label = "repeated "
        elif field.proto3_optional:
            label = "optional "
        return f"{inner_pad}{label}{tname} {field.name} = {field.number};"

    for field in plain:
        out.append(field_line(field, pad + "  "))
    for index, fields in sorted(oneof_fields.items()):
        out.append(f"{pad}  oneof {msg.oneof_decl[index].name} {{")
        for field in fields:
            out.append(field_line(field, pad + "    "))
        out.append(f"{pad}  }}")
    out.append(f"{pad}}}")


def render(fd):
    out = [f'syntax = "{fd.syntax or "proto2"}";', ""]
    if fd.package:
        out += [f"package {fd.package};", ""]
    for dep in fd.dependency:
        out.append(f'import "{dep}";')
    if fd.dependency:
        out.append("")
    if fd.options.HasField("csharp_namespace"):
        out += [f'option csharp_namespace = "{fd.options.csharp_namespace}";', ""]
    for enum in fd.enum_type:
        render_enum(enum, 0, out)
        out.append("")
    for msg in fd.message_type:
        render_message(msg, 0, fd.package, out)
        out.append("")
    for service in fd.service:
        out.append(f"service {service.name} {{")
        for method in service.method:
            req = method.input_type.lstrip(".")
            res = method.output_type.lstrip(".")
            if fd.package:
                req = req.removeprefix(fd.package + ".")
                res = res.removeprefix(fd.package + ".")
            cs = "stream " if method.client_streaming else ""
            ss = "stream " if method.server_streaming else ""
            out.append(f"  rpc {method.name}({cs}{req}) returns ({ss}{res});")
        out.append("}")
        out.append("")
    return "\n".join(out)


def main(argv):
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    fd = descriptor_pb2.FileDescriptorProto()
    with open(argv[1], "rb") as fh:
        fd.ParseFromString(fh.read())
    text = render(fd)
    if len(argv) > 2:
        with open(argv[2], "w", encoding="utf-8") as fh:
            fh.write(text)
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
