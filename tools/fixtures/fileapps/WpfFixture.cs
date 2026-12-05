// Stand-in windows for the UI Automation file-app adapters (test fixture).
//
// The executable is copied under the names the adapters look for; the
// file name picks what it imitates:
//
//   Files.exe         window "Files": DesktopChildSiteBridge > CurrentPathGet / CurrentPathSet
//   OneCommander.exe  window "OneCommander": CurrentPathGet / CurrentPathSet as direct children
//   wps.exe           UIA class KcfdFileDialog > KcfdFilterWidget > KcfdComboBox > QLineEdit
//
// Setting CurrentPathSet "navigates": CurrentPathGet and the title follow.
// Enter in the WPS file-name box sets the title to "opened:<text>".
// Usage: <exe> [--offscreen] [initial folder]
//
// Build (from scripts/build-fixtures.sh) with the .NET Framework compiler:
//   csc /target:winexe /r:PresentationFramework.dll /r:PresentationCore.dll /r:WindowsBase.dll /r:System.Xaml.dll WpfFixture.cs

using System;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Input;

class ClassPane : Border
{
    public string UiaClass;
    protected override AutomationPeer OnCreateAutomationPeer() { return new ClassPanePeer(this); }
}

class ClassPanePeer : FrameworkElementAutomationPeer
{
    public ClassPanePeer(ClassPane owner) : base(owner) { }
    protected override string GetClassNameCore() { return ((ClassPane)Owner).UiaClass; }
    protected override AutomationControlType GetAutomationControlTypeCore() { return AutomationControlType.Pane; }
}

class ClassTextBox : TextBox
{
    public string UiaClass;
    protected override AutomationPeer OnCreateAutomationPeer() { return new ClassTextBoxPeer(this); }
}

class ClassTextBoxPeer : TextBoxAutomationPeer
{
    public ClassTextBoxPeer(ClassTextBox owner) : base(owner) { }
    protected override string GetClassNameCore() { return ((ClassTextBox)Owner).UiaClass ?? base.GetClassNameCore(); }
}

class FixtureWindow : Window
{
    public string UiaClass;
    protected override AutomationPeer OnCreateAutomationPeer() { return new FixtureWindowPeer(this); }
}

class FixtureWindowPeer : WindowAutomationPeer
{
    public FixtureWindowPeer(FixtureWindow owner) : base(owner) { }
    protected override string GetClassNameCore() { return ((FixtureWindow)Owner).UiaClass ?? base.GetClassNameCore(); }
}

static class Program
{
    static ClassTextBox Box(string id, string uiaClass, string text)
    {
        var tb = new ClassTextBox { UiaClass = uiaClass, Text = text, Margin = new Thickness(4) };
        AutomationProperties.SetAutomationId(tb, id);
        return tb;
    }

    [STAThread]
    static void Main(string[] args)
    {
        string mode = Path.GetFileNameWithoutExtension(Environment.GetCommandLineArgs()[0]).ToLowerInvariant();
        string initial = @"C:\Windows";
        bool offscreen = false;
        foreach (var a in args) { if (a == "--offscreen") offscreen = true; else initial = a; }
        var w = new FixtureWindow { Width = 520, Height = 220, ShowActivated = false };
        if (offscreen) { w.WindowStartupLocation = WindowStartupLocation.Manual; w.Left = -10000; w.Top = -10000; w.ShowInTaskbar = false; }
        var stack = new StackPanel();
        if (mode == "files" || mode == "onecommander")
        {
            var get = Box("CurrentPathGet", null, initial);
            var set = Box("CurrentPathSet", null, "");
            string suffix = mode == "files" ? " - Files" : "";
            w.Title = mode == "files" ? "Files" : "OneCommander";
            set.TextChanged += (s, e) =>
            {
                if (set.Text.Length == 0) return;
                get.Text = set.Text;
                if (mode == "files") w.Title = Path.GetFileName(set.Text.TrimEnd('\\')) + suffix;
            };
            stack.Children.Add(get);
            stack.Children.Add(set);
            if (mode == "files")
                w.Content = new ClassPane { UiaClass = "Microsoft.UI.Content.DesktopChildSiteBridge", Child = stack };
            else
                w.Content = stack;
        }
        else
        {
            w.Title = "Open";
            w.UiaClass = "KcfdFileDialog";
            var typeCombo = new ClassPane { UiaClass = "KcfdComboBox", Child = new Label { Content = "All files (*.*)" } };
            var name = Box("", "QLineEdit", "");
            name.KeyDown += (s, e) => { if (e.Key == Key.Enter) w.Title = "opened:" + name.Text; };
            var nameCombo = new ClassPane { UiaClass = "KcfdComboBox", Child = name };
            var inner = new StackPanel();
            inner.Children.Add(typeCombo);
            inner.Children.Add(nameCombo);
            var filter = new ClassPane { UiaClass = "KcfdFilterWidget", Child = inner };
            stack.Children.Add(new Label { Content = "WPS file dialog stand-in" });
            stack.Children.Add(filter);
            w.Content = stack;
        }
        new Application().Run(w);
    }
}
