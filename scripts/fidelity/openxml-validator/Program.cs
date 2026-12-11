using System.Text.Json;
using DocumentFormat.OpenXml;
using DocumentFormat.OpenXml.Packaging;
using DocumentFormat.OpenXml.Validation;

if (args.Length != 1)
{
    Console.Error.WriteLine("Usage: OpenXmlValidatorTool <file.docx>");
    return 2;
}

using var doc = WordprocessingDocument.Open(args[0], false);
var errors = new OpenXmlValidator(FileFormatVersions.Microsoft365) { MaxNumberOfErrors = 0 }
    .Validate(doc)
    .Select(e => new {
        part = e.Part?.Uri.ToString(), id = e.Id, errorType = e.ErrorType.ToString(),
        path = e.Path?.XPath, node = e.Node?.LocalName, description = e.Description
    })
    .OrderBy(e => e.part, StringComparer.Ordinal)
    .ThenBy(e => e.id, StringComparer.Ordinal)
    .ThenBy(e => e.path, StringComparer.Ordinal)
    .ThenBy(e => e.node, StringComparer.Ordinal)
    .ThenBy(e => e.description, StringComparer.Ordinal);

Console.WriteLine(JsonSerializer.Serialize(errors));
return 0;
