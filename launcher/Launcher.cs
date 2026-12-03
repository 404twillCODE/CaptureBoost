// CaptureBoost.exe: first run sets up a private Python environment, then starts the app.
// NVIDIA and PyTorch packages are downloaded from their publishers, never redistributed.
// Built with the C# 5 compiler that ships with Windows (see build.ps1).
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Net;
using System.Reflection;
using System.Security.Cryptography;

static class Launcher
{
    const string UvVersion = "@UV_VERSION@";
    const string UvSha256 = "@UV_SHA256@";
    // Change this when the packages below change, to force a reinstall.
    const string EnvStamp = "1";
    const string NvvfxWheel = "https://pypi.nvidia.com/nvidia-vfx/nvidia_vfx-0.2.0.0-cp312-abi3-win_amd64.whl"
        + "#sha256=cebaa12411f7e22b39293205c5c4d07b8073d14ca1e0e7727ee4375207a36445";

    static int Main(string[] args)
    {
        try
        {
            string root = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "CaptureBoost");
            Directory.CreateDirectory(root);
            string python = Path.Combine(root, "env", "Scripts", "python.exe");
            string stamp = Path.Combine(root, "installed.txt");

            if (!File.Exists(python) || !File.Exists(stamp) || File.ReadAllText(stamp) != EnvStamp)
            {
                if (!Install(root, python)) return 1;
                File.WriteAllText(stamp, EnvStamp);
            }

            string script = Path.Combine(root, "captureboost.py");
            using (Stream source = Assembly.GetExecutingAssembly().GetManifestResourceStream("captureboost.py"))
            using (FileStream target = File.Create(script))
                source.CopyTo(target);

            bool selfTest = args.Length > 0 && args[0] == "--selftest";
            int code = Run(python, "\"" + script + "\"" + (selfTest ? " --selftest" : ""), root);
            if (code != 0 || selfTest) Pause();
            return code;
        }
        catch (Exception e)
        {
            Console.WriteLine("Error: " + e.Message);
            Pause();
            return 1;
        }
    }

    static bool Install(string root, string python)
    {
        Console.WriteLine("First-time setup downloads about 3-4 GB into:\n  " + root);
        Console.WriteLine("  uv " + UvVersion + "      github.com/astral-sh/uv");
        Console.WriteLine("  Python 3.12   (fetched by uv)");
        Console.WriteLine("  PyTorch       download.pytorch.org");
        Console.WriteLine("  NVIDIA VFX    pypi.nvidia.com (NVIDIA proprietary license applies)");
        Console.WriteLine("  PyAV, glfw, PyOpenGL, sounddevice, numpy from pypi.org");
        Console.Write("\nContinue? [y/N] ");
        string answer = Console.ReadLine();
        if (answer == null || answer.Trim().ToLowerInvariant() != "y") return false;

        ServicePointManager.SecurityProtocol |= SecurityProtocolType.Tls12;
        string zip = Path.Combine(root, "uv.zip");
        Console.WriteLine("Downloading uv...");
        using (WebClient web = new WebClient())
            web.DownloadFile("https://github.com/astral-sh/uv/releases/download/" + UvVersion
                + "/uv-x86_64-pc-windows-msvc.zip", zip);

        using (SHA256 sha = SHA256.Create())
        using (FileStream file = File.OpenRead(zip))
        {
            string hash = BitConverter.ToString(sha.ComputeHash(file)).Replace("-", "").ToLowerInvariant();
            if (hash != UvSha256) throw new Exception("uv download failed its checksum.");
        }

        string uv = Path.Combine(root, "uv.exe");
        using (ZipArchive archive = ZipFile.OpenRead(zip))
        {
            ZipArchiveEntry entry = archive.GetEntry("uv.exe");
            if (entry == null) throw new Exception("uv.exe missing from download.");
            entry.ExtractToFile(uv, true);
        }
        File.Delete(zip);

        string env = Path.Combine(root, "env");
        if (Directory.Exists(env)) Directory.Delete(env, true);
        Step(uv, "venv \"" + env + "\" --python 3.12 --managed-python", root);
        string pip = "pip install --python \"" + python + "\" ";
        Step(uv, pip + "torch==2.11.0+cu128 --index-url https://download.pytorch.org/whl/cu128", root);
        Step(uv, pip + "\"nvidia-vfx @ " + NvvfxWheel + "\" torch==2.11.0+cu128 av numpy glfw PyOpenGL sounddevice", root);
        // Only mark the install as done if everything imports and sees the GPU.
        Step(python, "-c \"import tkinter, av, glfw, OpenGL.GL, sounddevice, torch, nvvfx; "
            + "assert torch.cuda.is_available(), 'No CUDA GPU or driver too old'\"", root);
        return true;
    }

    static void Step(string exe, string arguments, string root)
    {
        if (Run(exe, arguments, root) != 0)
            throw new Exception("Setup step failed (see messages above). Run CaptureBoost again to retry.");
    }

    static int Run(string exe, string arguments, string root)
    {
        ProcessStartInfo info = new ProcessStartInfo(exe, arguments);
        info.UseShellExecute = false;
        info.WorkingDirectory = root;
        info.EnvironmentVariables["UV_PYTHON_INSTALL_DIR"] = Path.Combine(root, "python");
        info.EnvironmentVariables["UV_CACHE_DIR"] = Path.Combine(root, "cache");
        using (Process process = Process.Start(info))
        {
            process.WaitForExit();
            return process.ExitCode;
        }
    }

    static void Pause()
    {
        Console.WriteLine("\nPress Enter to close.");
        Console.ReadLine();
    }
}
